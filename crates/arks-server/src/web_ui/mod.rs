//! Embedded single-binary SSR Forge Web UI for `arks serve` (E8 — GitHub/GitLab common interface).
//!
//! Compile-time embedded assets (`include_str!`), strict HTML entity escaping on every dynamic
//! value, and `Content-Security-Policy: default-src 'self'; script-src 'self'`.
//! Never interferes with Git smart/dumb HTTP (`info/refs`, `git-upload-pack`,
//! `git-receive-pack`, `objects/`, `HEAD`) or Git LFS (`info/lfs/`).
//!
//! Spec: `sot:root/v0-2-0-scope-expansion` §2.8 (E8).

mod actions;
pub mod admin_2fa;
mod archives;
pub(crate) mod auth_api;
pub mod ci_runner;
mod code;
pub mod code_search;
pub(crate) mod conflict_ui;
mod diff;
mod editor;
mod enterprise;
mod forge;
mod forge_extras;
mod highlight;
pub(crate) mod kinetic_api;
pub(crate) mod kinetic_ui;
mod merge;
pub mod merge_queue;
mod multi_repo;
pub mod oauth_oidc;
pub mod org_rbac;
mod polish;
mod projects_wiki;
pub mod qr_svg;
pub mod saml;
mod sqlite_compat;
pub mod sqlite_store;
pub mod sse;
pub(crate) mod stacks;
pub mod store;
pub mod webauthn;

pub(crate) use actions::trigger_event_workflows;
pub(crate) use auth_api::check_git_http_auth;
pub use forge_extras::{
    LoopbackWebhookGuard, allow_loopback_webhooks_for_repo, is_ssrf_blocked_url,
    list_issue_templates, list_pull_request_templates, list_symmetric_repo_dir, resolve_codeowners,
    resolve_contributing_guide, resolve_funding_config, resolve_local_composite_action,
    resolve_pull_request_template, resolve_security_policy, resolve_symmetric_repo_file,
};
pub(crate) use forge_extras::{
    dispatch_webhook_event, is_branch_delete_protected, is_force_push_blocked,
};
pub use kinetic_ui::{generate_local_ui_csrf_token, local_kinetic_ui_page_handler};
pub(crate) use multi_repo::sync_global_auth_into_repo;
pub use multi_repo::{
    init_bare_repo, multi_repo_auth_dir, multi_repo_page_handler, multi_repo_page_handler_full,
    multi_repo_page_handler_opts,
};
pub use store::{
    active_forge_dir, forge_dir, legacy_server_leases_dir, resolve_forge_dir_for_read,
    resolve_forge_file_for_read, server_leases_dir,
};

use crate::http::{HttpRequest, HttpResponse};
use crate::serve::PageHandler;
use crate::web::core::ctx::{HtmxInfo, MountPrefix, RouteParams, SessionCtx, UiCtx};
use crate::web::core::html::{Render, SanitizedHtml};
use crate::web::core::route::AccessPolicy;
use crate::web::core::router::{Method, RouteMatch, Router};
use crate::web::ui::shell::{NavTab, Page, RepoHeaderView, RepoTab, ShellKind, respond_page};
use arks_object::{Commit, ObjectKind};
use arks_oid::Oid;
use arks_refs::RefTarget;
use arks_repo::Repository;
use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

pub const WEB_UI_CSP: &str = crate::web::core::headers::WEB_UI_CSP;

pub(crate) const ICON_DIR: &str = "<svg class=\"icon icon-dir\" viewBox=\"0 0 16 16\" aria-hidden=\"true\"><path d=\"M1.75 1A1.75 1.75 0 0 0 0 2.75v10.5C0 14.216.784 15 1.75 15h12.5A1.75 1.75 0 0 0 16 13.25v-8.5A1.75 1.75 0 0 0 14.25 3H7.5a.25.25 0 0 1-.2-.1l-.9-1.2C6.07 1.26 5.55 1 5 1H1.75Z\"/></svg>";
pub(crate) const ICON_FILE: &str = "<svg class=\"icon icon-file\" viewBox=\"0 0 16 16\" aria-hidden=\"true\"><path d=\"M2 1.75C2 .784 2.784 0 3.75 0h6.586c.464 0 .909.184 1.237.513l2.914 2.914c.329.328.513.773.513 1.237v9.586A1.75 1.75 0 0 1 13.25 16h-9.5A1.75 1.75 0 0 1 2 14.25Zm1.75-.25a.25.25 0 0 0-.25.25v12.5c0 .138.112.25.25.25h9.5a.25.25 0 0 0 .25-.25V6h-2.75A1.75 1.75 0 0 1 9 4.25V1.5Zm6.75.062V4.25c0 .138.112.25.25.25h2.688l-.011-.013-2.914-2.914-.013-.011Z\"/></svg>";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ActiveTab {
    Code,
    Issues,
    Pulls,
    Actions,
    Projects,
    Wiki,
    Security,
    Insights,
    Settings,
}

pub(crate) struct RepoContext {
    pub name: String,
    pub description: String,
    pub default_branch: String,
    pub branches: Vec<(String, Oid)>,
    pub tags: Vec<(String, Oid)>,
    pub clone_url: String,
    pub has_lfs: bool,
    pub mount: MountPrefix,
    pub session: Option<SessionCtx>,
    pub csrf_override: Option<String>,
    pub htmx: HtmxInfo,
    pub store: Option<Arc<store::ForgeStore>>,
}

impl UiCtx for RepoContext {
    fn mount(&self) -> &MountPrefix {
        &self.mount
    }

    fn htmx(&self) -> &HtmxInfo {
        &self.htmx
    }

    fn session(&self) -> Option<&SessionCtx> {
        self.session.as_ref()
    }

    fn csrf_token(&self) -> Option<&str> {
        self.csrf_override
            .as_deref()
            .or_else(|| self.session.as_ref().map(|s| s.csrf_token.as_str()))
    }
}

impl RepoContext {
    #[allow(dead_code)]
    fn from_repo(repo: &Repository, host: Option<&str>) -> Self {
        Self::from_repo_with_scheme(repo, host, false)
    }

    fn from_repo_with_scheme(repo: &Repository, host: Option<&str>, is_https: bool) -> Self {
        Self::build(
            repo,
            host,
            is_https,
            MountPrefix::root(),
            None,
            None,
            HtmxInfo::default(),
            None,
        )
    }

    fn from_request(
        repo: &Repository,
        req: &HttpRequest,
        mount: MountPrefix,
        store: Arc<store::ForgeStore>,
        csrf_override: Option<String>,
    ) -> Self {
        let session = auth_api::resolve_session_ctx(&store, req);
        let htmx = HtmxInfo::from_request(req);
        Self::build(
            repo,
            req.host.as_deref(),
            req.is_https(),
            mount,
            session,
            csrf_override,
            htmx,
            Some(store),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn build(
        repo: &Repository,
        host: Option<&str>,
        is_https: bool,
        mount: MountPrefix,
        session: Option<SessionCtx>,
        csrf_override: Option<String>,
        htmx: HtmxInfo,
        store: Option<Arc<store::ForgeStore>>,
    ) -> Self {
        let common = repo.common_dir();
        let name = common
            .file_name()
            .and_then(|s| s.to_str())
            .map(|n| {
                if n == ".git" {
                    common
                        .parent()
                        .and_then(|p| p.file_name())
                        .and_then(|s| s.to_str())
                        .unwrap_or("repository")
                        .to_string()
                } else {
                    n.trim_end_matches(".git").to_string()
                }
            })
            .unwrap_or_else(|| "repository".into());

        let description = fs::read_to_string(common.join("description"))
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty() && !s.starts_with("Unnamed repository"))
            .unwrap_or_else(|| "Self-hosted Git repository served by arks".into());

        let default_branch = head_branch_label(repo);
        let all_refs = repo.refs().list_refs("refs/").unwrap_or_default();
        let mut branches = Vec::new();
        let mut tags = Vec::new();
        for (rname, oid) in all_refs {
            if let Some(b) = rname.strip_prefix("refs/heads/") {
                branches.push((b.to_string(), oid));
            } else if let Some(t) = rname.strip_prefix("refs/tags/") {
                tags.push((t.to_string(), oid));
            }
        }
        let scheme = if is_https { "https" } else { "http" };
        let clone_url = format!(
            "{scheme}://{}{}",
            host.unwrap_or("127.0.0.1:8080"),
            mount.path("/")
        );
        let has_lfs = common.join("lfs").join("objects").is_dir();

        Self {
            name,
            description,
            default_branch,
            branches,
            tags,
            clone_url,
            has_lfs,
            mount,
            session,
            csrf_override,
            htmx,
            store,
        }
    }

    pub(crate) fn mount_prefix(&self) -> &str {
        self.mount.as_str()
    }

    pub(crate) fn csrf_hidden(&self) -> String {
        let Some(tok) = self.csrf_token() else {
            return String::new();
        };
        let mut buf = crate::web::core::html::HtmlBuf::with_capacity(96);
        buf.void_el(
            "input",
            &[
                crate::web::core::html::Attr::Type("hidden"),
                crate::web::core::html::Attr::Name("_csrf"),
                crate::web::core::html::Attr::Value(tok),
            ],
        );
        buf.finish()
    }

    pub(crate) fn redirect(&self, rel: &str) -> HttpResponse {
        redirect_see_other(&self.mount.path(rel))
    }

    pub(crate) fn forge_store(&self, git_dir: &std::path::Path) -> Arc<store::ForgeStore> {
        self.store
            .clone()
            .unwrap_or_else(|| store::ForgeStore::load_shared(git_dir))
    }
}

/// Strictly escape HTML special characters to prevent XSS.
pub fn html_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            other => out.push(other),
        }
    }
    out
}

pub(crate) fn render_partial(status: u16, fragment: &str) -> HttpResponse {
    HttpResponse {
        status,
        content_type: "text/html; charset=utf-8".into(),
        body: fragment.as_bytes().to_vec(),
        www_authenticate: None,
        extra_headers: vec![
            ("Content-Security-Policy".into(), WEB_UI_CSP.into()),
            ("X-Content-Type-Options".into(), "nosniff".into()),
        ],
    }
}

/// Render a typed [`Render`] main view inside the unified strict-CSP [`Page`] shell
/// with optional `v2.0` extra CSS/JS assets loaded cleanly in `<head>` and `Graph`/`Stacks` tabs.
pub(crate) fn render_view_ext<M: Render>(
    status: u16,
    ctx: &RepoContext,
    tab: RepoTab,
    title: &str,
    main: M,
    extra_css: &[&str],
    extra_js: &[&str],
) -> HttpResponse {
    let graph_href = ctx.path("/graph");
    let stacks_href = ctx.path("/stacks");
    let extra_tabs = [
        NavTab {
            label: "Graph",
            href: &graph_href,
            active: tab == RepoTab::Custom("Graph"),
            counter: None,
            icon: Some(crate::web::ui::Icon::GitGraph),
        },
        NavTab {
            label: "Stacks",
            href: &stacks_href,
            active: tab == RepoTab::Custom("Stacks"),
            counter: None,
            icon: Some(crate::web::ui::Icon::Layers),
        },
    ];
    let mut resp = respond_page(
        ctx,
        Page {
            status,
            title,
            description: &ctx.description,
            shell: ShellKind::Repo {
                header: RepoHeaderView::from_legacy(ctx),
                tab,
                extra_tabs: &extra_tabs,
            },
            main,
            extra_css,
            extra_js,
        },
    );
    if ctx.store.as_ref().is_some_and(|s| s.is_private()) {
        resp.extra_headers
            .push(("X-Robots-Tag".into(), "noindex, nofollow".into()));
    }
    resp
}

/// Render a typed [`Render`] main view inside the unified strict-CSP [`Page`] shell.
pub(crate) fn render_view<M: Render>(
    status: u16,
    ctx: &RepoContext,
    tab: ActiveTab,
    title: &str,
    main: M,
) -> HttpResponse {
    render_view_ext(
        status,
        ctx,
        RepoTab::from_legacy(tab),
        title,
        main,
        &[],
        &[],
    )
}

pub(crate) fn render_page_ext(
    status: u16,
    ctx: &RepoContext,
    tab: RepoTab,
    title: &str,
    main_html: &str,
    extra_css: &[&str],
    extra_js: &[&str],
) -> HttpResponse {
    render_view_ext(
        status,
        ctx,
        tab,
        title,
        SanitizedHtml::from_audited(main_html.to_string()),
        extra_css,
        extra_js,
    )
}

pub(crate) fn render_page(
    status: u16,
    ctx: &RepoContext,
    tab: ActiveTab,
    title: &str,
    main_html: &str,
) -> HttpResponse {
    render_view(
        status,
        ctx,
        tab,
        title,
        SanitizedHtml::from_audited(main_html.to_string()),
    )
}

pub(crate) fn redirect_see_other(location: &str) -> HttpResponse {
    HttpResponse {
        status: 303,
        content_type: "text/plain; charset=utf-8".into(),
        body: Vec::new(),
        www_authenticate: None,
        extra_headers: vec![
            ("Location".into(), location.into()),
            ("Content-Security-Policy".into(), WEB_UI_CSP.into()),
            ("X-Content-Type-Options".into(), "nosniff".into()),
        ],
    }
}

/// Build a [`PageHandler`] serving the embedded SSR Web UI for `git_dir`
/// (local Actions runner disabled unless `ARKS_SERVE_ALLOW_LOCAL_ACTIONS=1`).
pub fn web_ui_page_handler(git_dir: impl Into<PathBuf>) -> PageHandler {
    let allow = std::env::var("ARKS_SERVE_ALLOW_LOCAL_ACTIONS")
        .ok()
        .as_deref()
        == Some("1");
    web_ui_page_handler_with_actions(git_dir, allow)
}

/// Build a [`PageHandler`] serving the embedded SSR Web UI with explicit opt-in
/// control over local Actions workflow execution.
pub fn web_ui_page_handler_with_actions(
    git_dir: impl Into<PathBuf>,
    allow_local_actions: bool,
) -> PageHandler {
    let dir = git_dir.into();
    Arc::new(move |req: &HttpRequest| handle_web_ui_with_actions(&dir, req, allow_local_actions))
}

/// Route browser `GET`/`POST` requests to the embedded SSR Web UI (local Actions disabled).
pub fn handle_web_ui(git_dir: &std::path::Path, req: &HttpRequest) -> Option<HttpResponse> {
    handle_web_ui_with_actions(git_dir, req, false)
}

/// Route browser `GET`/`POST` requests to the embedded SSR Web UI; returns `None` for
/// Git smart/dumb HTTP and LFS paths so protocol traffic passes through untouched.
pub fn handle_web_ui_with_actions(
    git_dir: &std::path::Path,
    req: &HttpRequest,
    allow_local_actions: bool,
) -> Option<HttpResponse> {
    handle_web_ui_with_mount(git_dir, req, allow_local_actions, MountPrefix::root())
}

/// Route browser `GET`/`POST` requests with an explicit URL [`MountPrefix`]
/// (used by multi-repo hosting so views render mount-aware URLs and native CSRF at 1st pass).
pub(crate) fn handle_web_ui_with_mount(
    git_dir: &std::path::Path,
    req: &HttpRequest,
    allow_local_actions: bool,
    mount: MountPrefix,
) -> Option<HttpResponse> {
    handle_web_ui_with_mount_and_csrf(git_dir, req, allow_local_actions, mount, None)
}

/// Route browser `GET`/`POST` requests with an explicit URL [`MountPrefix`] and optional
/// per-process CSRF override (used by loopback `arks ui` to emit native 1st-pass CSRF).
pub(crate) fn handle_web_ui_with_mount_and_csrf(
    git_dir: &std::path::Path,
    req: &HttpRequest,
    allow_local_actions: bool,
    mount: MountPrefix,
    csrf_override: Option<&str>,
) -> Option<HttpResponse> {
    handle_web_ui_inner(git_dir, req, allow_local_actions, mount, csrf_override)
}

fn handle_web_ui_inner(
    git_dir: &std::path::Path,
    req: &HttpRequest,
    allow_local_actions: bool,
    mount: MountPrefix,
    csrf_override: Option<&str>,
) -> Option<HttpResponse> {
    if !matches!(
        req.method.as_str(),
        "GET" | "HEAD" | "OPTIONS" | "POST" | "PATCH" | "DELETE"
    ) {
        return None;
    }
    let path = req.path.as_str();
    // Never intercept Git smart/dumb HTTP or LFS routes.
    if path.contains("/info/refs")
        || path.contains("/info/lfs/")
        || path.contains("/git-upload-pack")
        || path.contains("/git-receive-pack")
        || path.starts_with("/objects/")
        || path == "/HEAD"
    {
        return None;
    }
    if let Some(asset_resp) = crate::web::core::assets::serve_core_asset(req) {
        return Some(asset_resp);
    }
    if let Some(pwa_resp) = crate::web::core::pwa::serve_pwa_route(req) {
        return Some(pwa_resp);
    }

    let Ok(mut repo) = Repository::open(git_dir) else {
        return Some(render_partial(500, "Repository unavailable\n"));
    };
    let shared_store = store::ForgeStore::load_shared(repo.common_dir());
    let ctx = RepoContext::from_request(
        &repo,
        req,
        mount,
        shared_store,
        csrf_override.map(String::from),
    );
    let query = req.query.as_str();

    if let Some(oauth_resp) = oauth_oidc::handle_oauth_oidc_route(&repo, &ctx, req) {
        return Some(oauth_resp);
    }
    // Wave 7 (G68): Enterprise Forge & Auth APIs (SAML, Conflicts, WebAuthn, Org RBAC, SSE, CI, Merge Queue).
    let is_v2_enterprise_api = path.starts_with("/auth/saml/")
        || path.starts_with("/api/v1/kinetic/conflicts")
        || path.starts_with("/api/v1/actions/")
        || path == "/api/v1/merge-queue"
        || path.starts_with("/api/v1/merge-queue/")
        || path.starts_with("/api/v1/auth/saml/")
        || path.starts_with("/api/v1/auth/webauthn/")
        || path == "/api/v1/orgs"
        || path.starts_with("/api/v1/orgs/")
        || path == "/api/v1/events/stream"
        || (path.starts_with("/api/v1/repos/")
            && (path.contains("/kinetic/conflicts")
                || path.contains("/actions/")
                || path.contains("/merge-queue")
                || path.contains("/events/")));
    if is_v2_enterprise_api {
        if let Err(resp) = crate::web::api::standards::check_body_quota(req) {
            return Some(resp);
        }
        let client_key = req.client_ip().unwrap_or("loopback");
        let rl = crate::web::api::standards::check_api_rate_limit(client_key);
        if !rl.allowed {
            return Some(crate::web::api::standards::rate_limit_exceeded_response(
                path, rl,
            ));
        }
        let strict_ci_sandbox = std::env::var("ARKS_SERVE_CI_STRICT_SANDBOX")
            .map(|v| !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no"))
            .unwrap_or(true);
        let eff_req_owned;
        let eff_req = if req.method == "HEAD" {
            let mut r = req.clone();
            r.method = "GET".into();
            eff_req_owned = r;
            &eff_req_owned
        } else {
            req
        };
        let resp = saml::handle_saml_route(&repo, eff_req)
            .or_else(|| conflict_ui::handle_conflict_api(&mut repo, &ctx, eff_req))
            .or_else(|| webauthn::handle_webauthn_route(&repo, eff_req))
            .or_else(|| org_rbac::handle_org_rbac_api(&repo, eff_req))
            .or_else(|| sse::handle_sse_route(&repo, eff_req))
            .or_else(|| {
                ci_runner::handle_ci_api(&repo, eff_req, allow_local_actions, strict_ci_sandbox, "")
            })
            .or_else(|| merge_queue::handle_merge_queue_api(&mut repo, eff_req));
        if let Some(mut api_resp) = resp {
            if req.method == "HEAD" {
                api_resp.body.clear();
            }
            crate::web::api::standards::attach_rate_limit_headers(&mut api_resp, rl);
            return Some(api_resp);
        }
    }

    // Kinetic v2.0 K-Forge JSON API (`/api/v1/kinetic/*`, `/api/v1/repos/{o}/{r}/kinetic/*`).
    if let Some(k_resp) = stacks::handle_kinetic_api(&repo, &ctx, req) {
        return Some(k_resp);
    }

    // Unified JSON REST API (`/api/v1/*`) sharing the single atomic ForgeStore.
    if req.method == "HEAD" {
        let mut get_req = req.clone();
        get_req.method = "GET".into();
        if let Some(api_resp) = auth_api::handle_unified_api(&repo, &ctx, &get_req) {
            return Some(api_resp);
        }
    } else if let Some(api_resp) = auth_api::handle_unified_api(&repo, &ctx, req) {
        return Some(api_resp);
    }

    let store_check = ctx.forge_store(repo.common_dir());
    let router = repo_router();
    if req.method == "OPTIONS" {
        let allowed = router.allowed_methods(path);
        if !allowed.is_empty() {
            return Some(HttpResponse {
                status: 204,
                content_type: "text/plain; charset=utf-8".into(),
                body: Vec::new(),
                www_authenticate: None,
                extra_headers: vec![(
                    "Allow".into(),
                    crate::web::core::router::format_allow_header(&allowed),
                )],
            });
        }
        return Some(not_found_response(&ctx));
    }
    match router.match_request(&req.method, path) {
        RouteMatch::Matched { route, params } => {
            if let Err(denied) =
                enforce_access_policy(route.policy, route.method, &store_check, req)
            {
                return Some(denied);
            }
            Some(dispatch_repo_route(
                route.handler,
                &mut repo,
                &ctx,
                req,
                query,
                &params,
                allow_local_actions,
            ))
        }
        RouteMatch::MethodNotAllowed { allow } => {
            if req.method == "POST" {
                if let Err(denied) =
                    enforce_access_policy(AccessPolicy::WriteRepo, Method::Post, &store_check, req)
                {
                    return Some(denied);
                }
            } else if let Err(denied) =
                enforce_access_policy(AccessPolicy::ReadRepo, Method::Get, &store_check, req)
            {
                return Some(denied);
            }
            Some(method_not_allowed_response(&ctx, &allow))
        }
        RouteMatch::NotFound => {
            if req.method == "POST" {
                if let Err(denied) =
                    enforce_access_policy(AccessPolicy::WriteRepo, Method::Post, &store_check, req)
                {
                    return Some(denied);
                }
                return Some(method_not_allowed_response(&ctx, &[]));
            }
            if let Err(denied) =
                enforce_access_policy(AccessPolicy::ReadRepo, Method::Get, &store_check, req)
            {
                return Some(denied);
            }
            Some(not_found_response(&ctx))
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RepoRoute {
    // Public auth & metadata
    PostRegister,
    PostLogin,
    PostLogout,
    PostDeviceCode,
    PostDeviceApprove,
    PostDeviceToken,
    GetRobots,
    GetLogin,
    GetRegister,
    GetDeviceApprove,
    // Settings & auth mutations
    PostAddSshKey,
    PostDeleteSshKey,
    PostCreateToken,
    PostRevokeToken,
    PostCreateWebhook,
    PostDeleteWebhook,
    PostTestWebhook,
    PostCreateBranchRule,
    PostDeleteBranchRule,
    PostAccessSettings,
    PostNotificationsMarkRead,
    PostToggleWatch,
    PostRepoSettings,
    PostChangePassword,
    PostRevokeOtherSessions,
    PostForceUnlockLease,
    PostMarkdownPreview,
    PostEnable2fa,
    PostDisable2fa,
    PostUpsertSecret,
    PostDeleteSecret,
    PostAdminUpdateRole,
    // Releases, issues, PRs, actions, editor, projects, wiki mutations
    PostCreateRelease,
    PostUploadAsset,
    PostCreatePr,
    PostCreateIssue,
    PostEditIssueComment,
    PostDeleteIssueComment,
    PostIssueComment,
    PostEditIssue,
    PostDeleteIssue,
    PostIssueReact,
    PostIssueState,
    PostIssueMeta,
    PostPullWildcard,
    PostLandStackBottom,
    PostRunWorkflow,
    PostCancelWorkflowRun,
    PostRerunWorkflow,
    PostUploadArtifact,
    PostEditFile,
    PostDeleteFile,
    PostUploadFile,
    PostCreateFile,
    PostCreateBranch,
    PostCreateTag,
    PostCreateCard,
    PostMoveCard,
    PostDeleteCard,
    PostUpsertWikiRoot,
    PostDeleteWiki,
    PostUpsertWikiSlug,
    // Read-only settings & admin
    GetSettingsKeys,
    GetSettingsTokens,
    GetSettingsWebhooks,
    GetSettingsBranches,
    GetSettingsAccess,
    GetSettings2fa,
    GetSettingsSecrets,
    GetSettingsRepo,
    GetSettingsProfile,
    GetAdminAuditVerify,
    GetAdminAuditCsv,
    GetAdminAuditJsonl,
    GetAdminDashboard,
    // Read-only forge & repository browsing
    GetArchive,
    GetCommitWildcard,
    GetPullsNew,
    GetPullsWildcard,
    GetCommitsAtom,
    GetReleasesAtom,
    GetActionLogPartial,
    GetActionDownloadArtifact,
    GetActionRunStream,
    GetActionRun,
    GetAgents,
    GetAgentTopology,
    GetKineticGraph,
    GetConflicts,
    GetStacks,
    GetReleases,
    GetDownloadReleaseAsset,
    GetHome,
    GetSearch,
    GetNotifications,
    GetEditFile,
    GetNewFile,
    GetBranches,
    GetTags,
    GetCommitsDefault,
    GetCommitsRev,
    GetCompareDefault,
    GetCompareSpec,
    GetTree,
    GetBlob,
    GetBlame,
    GetRaw,
    GetIssues,
    GetIssueDetail,
    GetPulls,
    GetActions,
    GetProjects,
    GetWiki,
    GetWikiPage,
    GetSecurity,
    GetInsights,
    GetSettings,
}

fn repo_router() -> &'static Router<RepoRoute> {
    static ROUTER: std::sync::OnceLock<Router<RepoRoute>> = std::sync::OnceLock::new();
    ROUTER.get_or_init(|| {
        let mut r = Router::new();
        // Public auth & metadata routes
        r.post("/register", AccessPolicy::Public, RepoRoute::PostRegister)
            .post("/login", AccessPolicy::Public, RepoRoute::PostLogin)
            .post("/logout", AccessPolicy::Public, RepoRoute::PostLogout)
            .post(
                "/login/device/code",
                AccessPolicy::Public,
                RepoRoute::PostDeviceCode,
            )
            .post(
                "/login/device",
                AccessPolicy::Public,
                RepoRoute::PostDeviceApprove,
            )
            .post(
                "/login/oauth/access_token",
                AccessPolicy::Public,
                RepoRoute::PostDeviceToken,
            )
            .get("/robots.txt", AccessPolicy::Public, RepoRoute::GetRobots)
            .get("/login", AccessPolicy::Public, RepoRoute::GetLogin)
            .get("/register", AccessPolicy::Public, RepoRoute::GetRegister)
            .get(
                "/login/device",
                AccessPolicy::Public,
                RepoRoute::GetDeviceApprove,
            );

        // State-mutating POST routes (centralized WriteRepo / WriteRepoUnarchive / Admin policies)
        r.post(
            "/settings/keys",
            AccessPolicy::WriteRepo,
            RepoRoute::PostAddSshKey,
        )
        .post(
            "/settings/keys/*rest",
            AccessPolicy::WriteRepo,
            RepoRoute::PostDeleteSshKey,
        )
        .post(
            "/settings/tokens",
            AccessPolicy::WriteRepo,
            RepoRoute::PostCreateToken,
        )
        .post(
            "/settings/tokens/:id/revoke",
            AccessPolicy::WriteRepo,
            RepoRoute::PostRevokeToken,
        )
        .post(
            "/settings/webhooks",
            AccessPolicy::WriteRepo,
            RepoRoute::PostCreateWebhook,
        )
        .post(
            "/settings/webhooks/:id/delete",
            AccessPolicy::WriteRepo,
            RepoRoute::PostDeleteWebhook,
        )
        .post(
            "/settings/webhooks/:id/test",
            AccessPolicy::WriteRepo,
            RepoRoute::PostTestWebhook,
        )
        .post(
            "/settings/branches",
            AccessPolicy::WriteRepo,
            RepoRoute::PostCreateBranchRule,
        )
        .post(
            "/settings/branches/*rest",
            AccessPolicy::WriteRepo,
            RepoRoute::PostDeleteBranchRule,
        )
        .post(
            "/settings/access",
            AccessPolicy::WriteRepo,
            RepoRoute::PostAccessSettings,
        )
        .post(
            "/notifications/mark-read",
            AccessPolicy::WriteRepo,
            RepoRoute::PostNotificationsMarkRead,
        )
        .post(
            "/watch",
            AccessPolicy::WriteRepo,
            RepoRoute::PostToggleWatch,
        )
        .post(
            "/settings/repo",
            AccessPolicy::WriteRepoUnarchive,
            RepoRoute::PostRepoSettings,
        )
        .post(
            "/settings/profile/password",
            AccessPolicy::WriteRepo,
            RepoRoute::PostChangePassword,
        )
        .post(
            "/settings/profile/sessions/revoke",
            AccessPolicy::WriteRepo,
            RepoRoute::PostRevokeOtherSessions,
        )
        .post(
            "/agents/leases/unlock",
            AccessPolicy::WriteRepo,
            RepoRoute::PostForceUnlockLease,
        )
        .post(
            "/markdown/preview",
            AccessPolicy::WriteRepo,
            RepoRoute::PostMarkdownPreview,
        )
        .post(
            "/settings/2fa",
            AccessPolicy::WriteRepo,
            RepoRoute::PostEnable2fa,
        )
        .post(
            "/settings/2fa/disable",
            AccessPolicy::WriteRepo,
            RepoRoute::PostDisable2fa,
        )
        .post(
            "/settings/secrets",
            AccessPolicy::WriteRepo,
            RepoRoute::PostUpsertSecret,
        )
        .post(
            "/settings/secrets/:name/delete",
            AccessPolicy::WriteRepo,
            RepoRoute::PostDeleteSecret,
        )
        .post(
            "/admin/users/:username/role",
            AccessPolicy::Admin,
            RepoRoute::PostAdminUpdateRole,
        )
        .post(
            "/releases",
            AccessPolicy::WriteRepo,
            RepoRoute::PostCreateRelease,
        )
        .post(
            "/releases/:id/assets",
            AccessPolicy::WriteRepo,
            RepoRoute::PostUploadAsset,
        )
        .post(
            "/pulls/new",
            AccessPolicy::WriteRepo,
            RepoRoute::PostCreatePr,
        )
        .post(
            "/pulls/*rest",
            AccessPolicy::WriteRepo,
            RepoRoute::PostPullWildcard,
        )
        .post(
            "/stacks/:id/land-bottom",
            AccessPolicy::WriteRepo,
            RepoRoute::PostLandStackBottom,
        )
        .post(
            "/issues",
            AccessPolicy::WriteRepo,
            RepoRoute::PostCreateIssue,
        )
        .post(
            "/issues/:id/comments/:idx/edit",
            AccessPolicy::WriteRepo,
            RepoRoute::PostEditIssueComment,
        )
        .post(
            "/issues/:id/comments/:idx/delete",
            AccessPolicy::WriteRepo,
            RepoRoute::PostDeleteIssueComment,
        )
        .post(
            "/issues/:id/comment",
            AccessPolicy::WriteRepo,
            RepoRoute::PostIssueComment,
        )
        .post(
            "/issues/:id/edit",
            AccessPolicy::WriteRepo,
            RepoRoute::PostEditIssue,
        )
        .post(
            "/issues/:id/delete",
            AccessPolicy::WriteRepo,
            RepoRoute::PostDeleteIssue,
        )
        .post(
            "/issues/:id/react",
            AccessPolicy::WriteRepo,
            RepoRoute::PostIssueReact,
        )
        .post(
            "/issues/:id/state",
            AccessPolicy::WriteRepo,
            RepoRoute::PostIssueState,
        )
        .post(
            "/issues/:id/meta",
            AccessPolicy::WriteRepo,
            RepoRoute::PostIssueMeta,
        )
        .post(
            "/actions/run",
            AccessPolicy::WriteRepo,
            RepoRoute::PostRunWorkflow,
        )
        .post(
            "/actions/runs/:id/cancel",
            AccessPolicy::WriteRepo,
            RepoRoute::PostCancelWorkflowRun,
        )
        .post(
            "/actions/runs/:id/rerun",
            AccessPolicy::WriteRepo,
            RepoRoute::PostRerunWorkflow,
        )
        .post(
            "/actions/runs/:id/artifacts",
            AccessPolicy::WriteRepo,
            RepoRoute::PostUploadArtifact,
        )
        .post(
            "/edit/*rest",
            AccessPolicy::WriteRepo,
            RepoRoute::PostEditFile,
        )
        .post(
            "/delete/*rest",
            AccessPolicy::WriteRepo,
            RepoRoute::PostDeleteFile,
        )
        .post(
            "/upload/*rev",
            AccessPolicy::WriteRepo,
            RepoRoute::PostUploadFile,
        )
        .post(
            "/new/*rev",
            AccessPolicy::WriteRepo,
            RepoRoute::PostCreateFile,
        )
        .post(
            "/branches/create",
            AccessPolicy::WriteRepo,
            RepoRoute::PostCreateBranch,
        )
        .post(
            "/tags/create",
            AccessPolicy::WriteRepo,
            RepoRoute::PostCreateTag,
        )
        .post(
            "/projects/cards",
            AccessPolicy::WriteRepo,
            RepoRoute::PostCreateCard,
        )
        .post(
            "/projects/cards/:id/move",
            AccessPolicy::WriteRepo,
            RepoRoute::PostMoveCard,
        )
        .post(
            "/projects/cards/:id/delete",
            AccessPolicy::WriteRepo,
            RepoRoute::PostDeleteCard,
        )
        .post(
            "/wiki",
            AccessPolicy::WriteRepo,
            RepoRoute::PostUpsertWikiRoot,
        )
        .post(
            "/wiki/:slug/delete",
            AccessPolicy::WriteRepo,
            RepoRoute::PostDeleteWiki,
        )
        .post(
            "/wiki/:slug",
            AccessPolicy::WriteRepo,
            RepoRoute::PostUpsertWikiSlug,
        );

        // Read-only settings, admin, and forge routes (centralized ReadRepo / Admin policies)
        r.get(
            "/settings/keys",
            AccessPolicy::ReadRepo,
            RepoRoute::GetSettingsKeys,
        )
        .get(
            "/settings/tokens",
            AccessPolicy::ReadRepo,
            RepoRoute::GetSettingsTokens,
        )
        .get(
            "/settings/webhooks",
            AccessPolicy::ReadRepo,
            RepoRoute::GetSettingsWebhooks,
        )
        .get(
            "/settings/branches",
            AccessPolicy::ReadRepo,
            RepoRoute::GetSettingsBranches,
        )
        .get(
            "/settings/access",
            AccessPolicy::ReadRepo,
            RepoRoute::GetSettingsAccess,
        )
        .get(
            "/settings/2fa",
            AccessPolicy::ReadRepo,
            RepoRoute::GetSettings2fa,
        )
        .get(
            "/settings/secrets",
            AccessPolicy::ReadRepo,
            RepoRoute::GetSettingsSecrets,
        )
        .get(
            "/settings/repo",
            AccessPolicy::ReadRepo,
            RepoRoute::GetSettingsRepo,
        )
        .get(
            "/settings/profile",
            AccessPolicy::ReadRepo,
            RepoRoute::GetSettingsProfile,
        )
        .get(
            "/admin/audit/verify",
            AccessPolicy::Admin,
            RepoRoute::GetAdminAuditVerify,
        )
        .get(
            "/admin/audit.csv",
            AccessPolicy::Admin,
            RepoRoute::GetAdminAuditCsv,
        )
        .get(
            "/admin/audit.jsonl",
            AccessPolicy::Admin,
            RepoRoute::GetAdminAuditJsonl,
        )
        .get("/admin", AccessPolicy::Admin, RepoRoute::GetAdminDashboard)
        .get(
            "/archive/*file",
            AccessPolicy::ReadRepo,
            RepoRoute::GetArchive,
        )
        .get(
            "/commit/*rest",
            AccessPolicy::ReadRepo,
            RepoRoute::GetCommitWildcard,
        )
        .get("/pulls/new", AccessPolicy::ReadRepo, RepoRoute::GetPullsNew)
        .get("/pulls", AccessPolicy::ReadRepo, RepoRoute::GetPulls)
        .get(
            "/pulls/*rest",
            AccessPolicy::ReadRepo,
            RepoRoute::GetPullsWildcard,
        )
        .get(
            "/commits.atom",
            AccessPolicy::ReadRepo,
            RepoRoute::GetCommitsAtom,
        )
        .get(
            "/releases.atom",
            AccessPolicy::ReadRepo,
            RepoRoute::GetReleasesAtom,
        )
        .get(
            "/actions/runs/:id/log-partial",
            AccessPolicy::ReadRepo,
            RepoRoute::GetActionLogPartial,
        )
        .get(
            "/actions/runs/:id/artifacts/*name",
            AccessPolicy::ReadRepo,
            RepoRoute::GetActionDownloadArtifact,
        )
        .get(
            "/actions/runs/:id/stream",
            AccessPolicy::ReadRepo,
            RepoRoute::GetActionRunStream,
        )
        .get(
            "/actions/runs/:id",
            AccessPolicy::ReadRepo,
            RepoRoute::GetActionRun,
        )
        .get("/actions", AccessPolicy::ReadRepo, RepoRoute::GetActions)
        .get("/agents", AccessPolicy::ReadRepo, RepoRoute::GetAgents)
        .get(
            "/agents/topology",
            AccessPolicy::ReadRepo,
            RepoRoute::GetAgentTopology,
        )
        .get("/graph", AccessPolicy::ReadRepo, RepoRoute::GetKineticGraph)
        .get(
            "/conflicts",
            AccessPolicy::ReadRepo,
            RepoRoute::GetConflicts,
        )
        .get("/stacks", AccessPolicy::ReadRepo, RepoRoute::GetStacks)
        .get("/releases", AccessPolicy::ReadRepo, RepoRoute::GetReleases)
        .get(
            "/releases/:id/assets/*filename",
            AccessPolicy::ReadRepo,
            RepoRoute::GetDownloadReleaseAsset,
        )
        .get("/", AccessPolicy::ReadRepo, RepoRoute::GetHome)
        .get("/search", AccessPolicy::ReadRepo, RepoRoute::GetSearch)
        .get(
            "/notifications",
            AccessPolicy::ReadRepo,
            RepoRoute::GetNotifications,
        )
        .get(
            "/edit/*rest",
            AccessPolicy::ReadRepo,
            RepoRoute::GetEditFile,
        )
        .get("/new/*rev", AccessPolicy::ReadRepo, RepoRoute::GetNewFile)
        .get("/branches", AccessPolicy::ReadRepo, RepoRoute::GetBranches)
        .get("/refs", AccessPolicy::ReadRepo, RepoRoute::GetBranches)
        .get("/tags", AccessPolicy::ReadRepo, RepoRoute::GetTags)
        .get(
            "/commits",
            AccessPolicy::ReadRepo,
            RepoRoute::GetCommitsDefault,
        )
        .get(
            "/commits/*rev",
            AccessPolicy::ReadRepo,
            RepoRoute::GetCommitsRev,
        )
        .get(
            "/compare",
            AccessPolicy::ReadRepo,
            RepoRoute::GetCompareDefault,
        )
        .get(
            "/compare/*spec",
            AccessPolicy::ReadRepo,
            RepoRoute::GetCompareSpec,
        )
        .get("/tree/*rest", AccessPolicy::ReadRepo, RepoRoute::GetTree)
        .get("/blob/*rest", AccessPolicy::ReadRepo, RepoRoute::GetBlob)
        .get("/blame/*rest", AccessPolicy::ReadRepo, RepoRoute::GetBlame)
        .get("/raw/*rest", AccessPolicy::ReadRepo, RepoRoute::GetRaw)
        .get("/issues", AccessPolicy::ReadRepo, RepoRoute::GetIssues)
        .get(
            "/issues/:id",
            AccessPolicy::ReadRepo,
            RepoRoute::GetIssueDetail,
        )
        .get("/projects", AccessPolicy::ReadRepo, RepoRoute::GetProjects)
        .get("/wiki", AccessPolicy::ReadRepo, RepoRoute::GetWiki)
        .get(
            "/wiki/:slug",
            AccessPolicy::ReadRepo,
            RepoRoute::GetWikiPage,
        )
        .get("/security", AccessPolicy::ReadRepo, RepoRoute::GetSecurity)
        .get("/insights", AccessPolicy::ReadRepo, RepoRoute::GetInsights)
        .get("/settings", AccessPolicy::ReadRepo, RepoRoute::GetSettings);
        r
    })
}

fn archived_repo_response() -> HttpResponse {
    HttpResponse {
        status: 403,
        content_type: "text/plain; charset=utf-8".into(),
        body: b"Forbidden: repository is archived (read-only).\n".to_vec(),
        www_authenticate: None,
        extra_headers: vec![("Content-Security-Policy".into(), WEB_UI_CSP.into())],
    }
}

fn enforce_access_policy(
    policy: AccessPolicy,
    method: Method,
    store: &store::ForgeStore,
    req: &HttpRequest,
) -> Result<(), HttpResponse> {
    match policy {
        AccessPolicy::Public => Ok(()),
        AccessPolicy::ReadRepo => auth_api::enforce_read_visibility(store, req),
        AccessPolicy::WriteRepo => {
            auth_api::enforce_write_rbac(store, req)?;
            if store.archived {
                return Err(archived_repo_response());
            }
            Ok(())
        }
        AccessPolicy::WriteRepoUnarchive => auth_api::enforce_write_rbac(store, req).map(|_| ()),
        AccessPolicy::Admin => {
            if method == Method::Get {
                auth_api::enforce_read_visibility(store, req)?;
                auth_api::enforce_admin_rbac(store, req)
            } else {
                auth_api::enforce_write_rbac(store, req)?;
                if store.archived {
                    return Err(archived_repo_response());
                }
                auth_api::enforce_admin_rbac(store, req)
            }
        }
    }
}

fn method_not_allowed_response(ctx: &RepoContext, allow: &[Method]) -> HttpResponse {
    let mut resp = render_page(
        405,
        ctx,
        ActiveTab::Code,
        "405 Method Not Allowed",
        "<div class=\"card\"><div class=\"card-body\">Method not allowed for this route.</div></div>",
    );
    if !allow.is_empty() {
        resp.extra_headers.push((
            "Allow".into(),
            crate::web::core::router::format_allow_header(allow),
        ));
    }
    resp
}

fn not_found_response(ctx: &RepoContext) -> HttpResponse {
    render_page(
        404,
        ctx,
        ActiveTab::Code,
        "404 Not Found",
        "<div class=\"card\"><div class=\"card-body\">Page not found.</div></div>",
    )
}

fn dispatch_repo_route(
    route: RepoRoute,
    repo: &mut Repository,
    ctx: &RepoContext,
    req: &HttpRequest,
    query: &str,
    params: &RouteParams,
    allow_local_actions: bool,
) -> HttpResponse {
    match route {
        RepoRoute::PostRegister => auth_api::handle_register(repo, ctx, req),
        RepoRoute::PostLogin => auth_api::handle_login(repo, ctx, req),
        RepoRoute::PostLogout => auth_api::handle_logout(repo, ctx, req),
        RepoRoute::PostDeviceCode => auth_api::handle_device_code(repo, ctx),
        RepoRoute::PostDeviceApprove => auth_api::handle_device_approve(repo, ctx, req),
        RepoRoute::PostDeviceToken => auth_api::handle_device_token(repo, req),
        RepoRoute::GetRobots => HttpResponse {
            status: 200,
            content_type: "text/plain; charset=utf-8".into(),
            body: b"User-agent: *\nDisallow: /admin\nDisallow: /settings\n".to_vec(),
            www_authenticate: None,
            extra_headers: vec![("X-Content-Type-Options".into(), "nosniff".into())],
        },
        RepoRoute::GetLogin => auth_api::render_login(repo, ctx),
        RepoRoute::GetRegister => auth_api::render_register(repo, ctx),
        RepoRoute::GetDeviceApprove => auth_api::render_device_approve(repo, ctx),
        RepoRoute::PostAddSshKey => auth_api::handle_add_ssh_key(repo, ctx, req),
        RepoRoute::PostDeleteSshKey => {
            let rest = params.get("rest").unwrap_or("");
            if let Some(user_and_idx) = rest.strip_suffix("/delete")
                && let Some((user, idx_str)) = user_and_idx.rsplit_once('/')
            {
                return auth_api::handle_delete_ssh_key(repo, ctx, req, user, idx_str);
            }
            method_not_allowed_response(ctx, &[])
        }
        RepoRoute::PostCreateToken => auth_api::handle_create_token(repo, ctx, req),
        RepoRoute::PostRevokeToken => {
            auth_api::handle_revoke_token(repo, ctx, req, params.get("id").unwrap_or(""))
        }
        RepoRoute::PostCreateWebhook => forge_extras::handle_create_webhook(repo, ctx, req),
        RepoRoute::PostDeleteWebhook => {
            forge_extras::handle_delete_webhook(repo, ctx, params.get("id").unwrap_or(""))
        }
        RepoRoute::PostTestWebhook => {
            forge_extras::handle_test_webhook(repo, ctx, params.get("id").unwrap_or(""))
        }
        RepoRoute::PostCreateBranchRule => forge_extras::handle_create_branch_rule(repo, ctx, req),
        RepoRoute::PostDeleteBranchRule => {
            let rest = params.get("rest").unwrap_or("");
            if let Some(pat) = rest.strip_suffix("/delete") {
                let pat = crate::http::percent_decode_path(pat);
                return forge_extras::handle_delete_branch_rule(repo, ctx, &pat);
            }
            method_not_allowed_response(ctx, &[])
        }
        RepoRoute::PostAccessSettings => enterprise::handle_access_settings(repo, ctx, req),
        RepoRoute::PostNotificationsMarkRead => {
            enterprise::handle_mark_notifications_read(repo, ctx, req)
        }
        RepoRoute::PostToggleWatch => enterprise::handle_toggle_watch(repo, ctx, req),
        RepoRoute::PostRepoSettings => polish::handle_repo_settings(repo, ctx, req),
        RepoRoute::PostChangePassword => polish::handle_change_password(repo, ctx, req),
        RepoRoute::PostRevokeOtherSessions => polish::handle_revoke_other_sessions(repo, ctx, req),
        RepoRoute::PostForceUnlockLease => polish::handle_force_unlock_lease(repo, ctx, req),
        RepoRoute::PostMarkdownPreview => polish::handle_markdown_preview(ctx, req),
        RepoRoute::PostEnable2fa => admin_2fa::handle_enable_2fa(repo, ctx, req),
        RepoRoute::PostDisable2fa => admin_2fa::handle_disable_2fa(repo, ctx, req),
        RepoRoute::PostUpsertSecret => actions::handle_upsert_secret(repo, ctx, req),
        RepoRoute::PostDeleteSecret => {
            actions::handle_delete_secret(repo, ctx, params.get("name").unwrap_or(""))
        }
        RepoRoute::PostAdminUpdateRole => admin_2fa::handle_admin_update_role(
            repo,
            ctx,
            params.get("username").unwrap_or(""),
            req,
        ),
        RepoRoute::PostCreateRelease => forge_extras::handle_create_release(repo, ctx, req),
        RepoRoute::PostUploadAsset => {
            forge_extras::handle_upload_asset(repo, ctx, params.get("id").unwrap_or(""), req)
        }
        RepoRoute::PostCreatePr => forge_extras::handle_create_pr(repo, ctx, req),
        RepoRoute::PostCreateIssue => forge::handle_create_issue(repo, ctx, req),
        RepoRoute::PostEditIssueComment => forge::handle_edit_issue_comment(
            repo,
            ctx,
            params.get("id").unwrap_or(""),
            params.get("idx").unwrap_or(""),
            req,
        ),
        RepoRoute::PostDeleteIssueComment => forge::handle_delete_issue_comment(
            repo,
            ctx,
            params.get("id").unwrap_or(""),
            params.get("idx").unwrap_or(""),
        ),
        RepoRoute::PostIssueComment => {
            forge::handle_issue_comment(repo, ctx, params.get("id").unwrap_or(""), req)
        }
        RepoRoute::PostEditIssue => {
            forge::handle_edit_issue(repo, ctx, params.get("id").unwrap_or(""), req)
        }
        RepoRoute::PostDeleteIssue => {
            forge::handle_delete_issue(repo, ctx, params.get("id").unwrap_or(""))
        }
        RepoRoute::PostIssueReact => {
            polish::handle_issue_react(repo, ctx, params.get("id").unwrap_or(""), req)
        }
        RepoRoute::PostIssueState => {
            forge::handle_issue_state(repo, ctx, params.get("id").unwrap_or(""))
        }
        RepoRoute::PostIssueMeta => {
            forge::handle_issue_meta(repo, ctx, params.get("id").unwrap_or(""), req)
        }
        RepoRoute::PostPullWildcard => {
            let rest = params.get("rest").unwrap_or("");
            if let Some(branch) = rest.strip_suffix("/edit") {
                return forge::handle_edit_pr(repo, ctx, branch, req);
            }
            if let Some(branch) = rest.strip_suffix("/draft") {
                return polish::handle_toggle_pr_draft(repo, ctx, branch);
            }
            if let Some(branch) = rest.strip_suffix("/reviewers") {
                return polish::handle_assign_pr_reviewers(repo, ctx, branch, req);
            }
            if let Some(branch) = rest.strip_suffix("/state") {
                return polish::handle_toggle_pr_state(repo, ctx, branch);
            }
            if let Some(branch) = rest.strip_suffix("/inline-comment") {
                return forge_extras::handle_inline_comment(repo, ctx, branch, req);
            }
            if let Some((branch_part, id_part)) = rest.rsplit_once("/inline-comment/")
                && let Some(id_str) = id_part.strip_suffix("/resolve")
            {
                return forge_extras::handle_resolve_inline(repo, ctx, branch_part, id_str);
            }
            if let Some(branch) = rest.strip_suffix("/review") {
                return forge_extras::handle_pr_review_verdict(repo, ctx, branch, req);
            }
            if let Some(branch) = rest.strip_suffix("/comment") {
                return forge::handle_pr_comment(repo, ctx, branch, req);
            }
            if let Some(branch) = rest.strip_suffix("/merge") {
                return forge::handle_pr_merge(repo, ctx, branch, req);
            }
            if let Some(branch) = rest.strip_suffix("/delete-branch") {
                return forge::handle_pr_delete_branch_with_req(repo, ctx, branch, Some(req));
            }
            method_not_allowed_response(ctx, &[])
        }
        RepoRoute::PostLandStackBottom => stacks::handle_web_land_stack_bottom_with_req(
            repo,
            ctx,
            params.get("id").unwrap_or(""),
            Some(req),
        ),
        RepoRoute::PostRunWorkflow => {
            actions::handle_run_workflow(repo, ctx, req, allow_local_actions)
        }
        RepoRoute::PostCancelWorkflowRun => actions::handle_cancel_workflow_run(
            repo,
            ctx,
            params.get("id").unwrap_or(""),
            allow_local_actions,
        ),
        RepoRoute::PostRerunWorkflow => polish::handle_rerun_workflow(
            repo,
            ctx,
            params.get("id").unwrap_or(""),
            req,
            allow_local_actions,
        ),
        RepoRoute::PostUploadArtifact => {
            admin_2fa::handle_upload_artifact(repo, ctx, params.get("id").unwrap_or(""), req)
        }
        RepoRoute::PostEditFile => {
            let rest = params.get("rest").unwrap_or("");
            let (rev, subpath) = split_rev_and_path(repo, rest);
            let (rev_s, sub_s) = (rev.to_string(), subpath.to_string());
            editor::handle_save_file(repo, ctx, &rev_s, &sub_s, req)
        }
        RepoRoute::PostDeleteFile => {
            let rest = params.get("rest").unwrap_or("");
            let (rev, subpath) = split_rev_and_path(repo, rest);
            let (rev_s, sub_s) = (rev.to_string(), subpath.to_string());
            editor::handle_delete_file(repo, ctx, &rev_s, &sub_s, req)
        }
        RepoRoute::PostUploadFile => {
            let rev = params.get("rev").unwrap_or("");
            if rev.is_empty() {
                return method_not_allowed_response(ctx, &[]);
            }
            editor::handle_upload_file(repo, ctx, rev, req)
        }
        RepoRoute::PostCreateFile => {
            let rev = params.get("rev").unwrap_or("");
            if rev.is_empty() {
                return method_not_allowed_response(ctx, &[]);
            }
            editor::handle_create_file(repo, ctx, rev, req)
        }
        RepoRoute::PostCreateBranch => editor::handle_create_branch(repo, ctx, req),
        RepoRoute::PostCreateTag => editor::handle_create_tag(repo, ctx, req),
        RepoRoute::PostCreateCard => projects_wiki::handle_create_card(repo, ctx, req),
        RepoRoute::PostMoveCard => {
            projects_wiki::handle_move_card(repo, ctx, params.get("id").unwrap_or(""), req)
        }
        RepoRoute::PostDeleteCard => {
            projects_wiki::handle_delete_card(repo, ctx, params.get("id").unwrap_or(""))
        }
        RepoRoute::PostUpsertWikiRoot => projects_wiki::handle_upsert_wiki(repo, ctx, None, req),
        RepoRoute::PostDeleteWiki => {
            projects_wiki::handle_delete_wiki(repo, ctx, params.get("slug").unwrap_or(""))
        }
        RepoRoute::PostUpsertWikiSlug => {
            projects_wiki::handle_upsert_wiki(repo, ctx, params.get("slug"), req)
        }
        RepoRoute::GetSettingsKeys => auth_api::render_ssh_keys(repo, ctx, req),
        RepoRoute::GetSettingsTokens => auth_api::render_tokens(repo, ctx, req),
        RepoRoute::GetSettingsWebhooks => forge_extras::render_webhooks(repo, ctx),
        RepoRoute::GetSettingsBranches => forge_extras::render_branch_rules(repo, ctx),
        RepoRoute::GetSettingsAccess => enterprise::render_access_settings(repo, ctx),
        RepoRoute::GetSettings2fa => admin_2fa::render_2fa_settings(repo, ctx, req),
        RepoRoute::GetSettingsSecrets => actions::render_secrets_settings(repo, ctx),
        RepoRoute::GetSettingsRepo => polish::render_repo_settings(repo, ctx),
        RepoRoute::GetSettingsProfile => polish::render_profile_settings(repo, ctx, req),
        RepoRoute::GetAdminAuditVerify => admin_2fa::handle_verify_audit_chain(repo),
        RepoRoute::GetAdminAuditCsv => polish::export_audit_log(repo, ctx, false),
        RepoRoute::GetAdminAuditJsonl => polish::export_audit_log(repo, ctx, true),
        RepoRoute::GetAdminDashboard => admin_2fa::render_admin_dashboard(repo, ctx, query),
        RepoRoute::GetArchive => {
            let file = params.get("file").unwrap_or("");
            if file.is_empty() {
                return not_found_response(ctx);
            }
            archives::handle_archive_download(repo, &ctx.name, file)
        }
        RepoRoute::GetCommitWildcard => {
            let rest = params.get("rest").unwrap_or("");
            if let Some(rev) = rest.strip_suffix(".patch") {
                return archives::handle_commit_patch(repo, rev, true);
            }
            if let Some(rev) = rest.strip_suffix(".diff") {
                return archives::handle_commit_patch(repo, rev, false);
            }
            diff::render_commit(repo, ctx, rest)
        }
        RepoRoute::GetPullsNew => forge_extras::render_new_pr(repo, ctx),
        RepoRoute::GetPullsWildcard => {
            let rest = params.get("rest").unwrap_or("");
            if let Some(branch) = rest.strip_suffix(".patch") {
                return archives::handle_pr_patch(repo, &ctx.default_branch, branch, true);
            }
            if let Some(branch) = rest.strip_suffix(".diff") {
                return archives::handle_pr_patch(repo, &ctx.default_branch, branch, false);
            }
            if rest.is_empty() {
                return not_found_response(ctx);
            }
            forge::render_pr_detail(repo, ctx, rest)
        }
        RepoRoute::GetCommitsAtom => polish::render_commits_atom(repo, ctx),
        RepoRoute::GetReleasesAtom => polish::render_releases_atom(repo, ctx),
        RepoRoute::GetActionLogPartial => {
            polish::render_action_log_partial(repo, ctx, params.get("id").unwrap_or(""))
        }
        RepoRoute::GetActionDownloadArtifact => admin_2fa::handle_download_artifact(
            repo,
            params.get("id").unwrap_or(""),
            params.get("name").unwrap_or(""),
        ),
        RepoRoute::GetActionRunStream => {
            actions::render_action_run_stream(repo, ctx, params.get("id").unwrap_or(""))
        }
        RepoRoute::GetActionRun => {
            let id_str = params.get("id").unwrap_or("");
            if !id_str.chars().all(|c| c.is_ascii_digit()) || id_str.is_empty() {
                return not_found_response(ctx);
            }
            actions::render_action_run(repo, ctx, id_str)
        }
        RepoRoute::GetAgents => enterprise::render_agents_dashboard(repo, ctx),
        RepoRoute::GetAgentTopology => kinetic_ui::render_agent_topology(repo, ctx),
        RepoRoute::GetKineticGraph => kinetic_ui::render_kinetic_graph(repo, ctx),
        RepoRoute::GetConflicts => conflict_ui::render_conflicts_page(repo, ctx),
        RepoRoute::GetStacks => stacks::render_stacks(repo, ctx),
        RepoRoute::GetReleases => forge_extras::render_releases(repo, ctx),
        RepoRoute::GetDownloadReleaseAsset => forge_extras::handle_download_asset(
            repo,
            params.get("id").unwrap_or(""),
            params.get("filename").unwrap_or(""),
        ),
        RepoRoute::GetHome => code::render_tree(repo, ctx, &ctx.default_branch, ""),
        RepoRoute::GetSearch => code_search::render_code_search_page(repo, req, ctx),
        RepoRoute::GetNotifications => editor::render_notifications(repo, ctx, query),
        RepoRoute::GetEditFile => {
            let rest = params.get("rest").unwrap_or("");
            let (rev, subpath) = split_rev_and_path(repo, rest);
            editor::render_edit_file(repo, ctx, rev, subpath)
        }
        RepoRoute::GetNewFile => {
            let rev = params.get("rev").unwrap_or("");
            if rev.is_empty() {
                return not_found_response(ctx);
            }
            editor::render_new_file(repo, ctx, rev)
        }
        RepoRoute::GetBranches => code::render_branches(ctx),
        RepoRoute::GetTags => code::render_tags(ctx),
        RepoRoute::GetCommitsDefault => code::render_commits(repo, ctx, &ctx.default_branch, query),
        RepoRoute::GetCommitsRev => {
            code::render_commits(repo, ctx, params.get("rev").unwrap_or(""), query)
        }
        RepoRoute::GetCompareDefault => diff::render_compare(repo, ctx, ""),
        RepoRoute::GetCompareSpec => {
            diff::render_compare(repo, ctx, params.get("spec").unwrap_or(""))
        }
        RepoRoute::GetTree => {
            let rest = params.get("rest").unwrap_or("");
            let (rev, subpath) = split_rev_and_path(repo, rest);
            code::render_tree(repo, ctx, rev, subpath)
        }
        RepoRoute::GetBlob => {
            let rest = params.get("rest").unwrap_or("");
            let (rev, subpath) = split_rev_and_path(repo, rest);
            code::render_blob(repo, ctx, rev, subpath)
        }
        RepoRoute::GetBlame => {
            let rest = params.get("rest").unwrap_or("");
            let (rev, subpath) = split_rev_and_path(repo, rest);
            code::render_blame(repo, ctx, rev, subpath)
        }
        RepoRoute::GetRaw => {
            let rest = params.get("rest").unwrap_or("");
            let (rev, subpath) = split_rev_and_path(repo, rest);
            code::render_raw(repo, rev, subpath)
        }
        RepoRoute::GetIssues => forge::render_issues(repo, ctx, query),
        RepoRoute::GetIssueDetail => {
            let id_str = params.get("id").unwrap_or("");
            if !id_str.chars().all(|c| c.is_ascii_digit()) || id_str.is_empty() {
                return not_found_response(ctx);
            }
            forge::render_issue_detail(repo, ctx, id_str)
        }
        RepoRoute::GetPulls => forge::render_pulls(repo, ctx),
        RepoRoute::GetActions => actions::render_actions(repo, ctx, allow_local_actions),
        RepoRoute::GetProjects => projects_wiki::render_projects(repo, ctx),
        RepoRoute::GetWiki => projects_wiki::render_wiki(repo, ctx),
        RepoRoute::GetWikiPage => {
            projects_wiki::render_wiki_page(repo, ctx, params.get("slug").unwrap_or(""))
        }
        RepoRoute::GetSecurity => forge::render_security(repo, ctx),
        RepoRoute::GetInsights => forge::render_insights(repo, ctx),
        RepoRoute::GetSettings => forge::render_settings(repo, ctx),
    }
}

fn is_safe_rev_candidate(cand: &str) -> bool {
    !cand.is_empty()
        && !cand.starts_with('/')
        && !cand.ends_with('/')
        && !cand.contains("..")
        && !cand.contains('\\')
}

/// Split `<rev>/<subpath>` by resolving the longest matching branch/tag/OID prefix
/// so slash-containing branches (`feature/foo/src/lib.rs`, `arks/stack/abcd1234/README.md`)
/// resolve cleanly across `/tree/`, `/blob/`, `/blame/`, `/raw/`, `/edit/`, `/delete/`.
fn split_rev_and_path<'a>(repo: &Repository, rest: &'a str) -> (&'a str, &'a str) {
    if is_safe_rev_candidate(rest) && resolve_rev_oid(repo, rest).is_some() {
        return (rest, "");
    }
    for (idx, b) in rest.bytes().enumerate().rev() {
        if b == b'/' {
            let cand = &rest[..idx];
            if is_safe_rev_candidate(cand) && resolve_rev_oid(repo, cand).is_some() {
                return (cand, &rest[idx + 1..]);
            }
        }
    }
    match rest.split_once('/') {
        Some((r, p)) => (r, p),
        None => (rest, ""),
    }
}

pub(crate) fn head_branch_label(repo: &Repository) -> String {
    match repo.head_target() {
        Ok(RefTarget::Symbolic(s)) => s.strip_prefix("refs/heads/").unwrap_or(&s).to_string(),
        Ok(RefTarget::Direct(o)) => o.to_hex()[..7.min(o.to_hex().len())].to_string(),
        Err(_) => "HEAD".into(),
    }
}

pub(crate) fn resolve_rev_oid(repo: &Repository, rev: &str) -> Option<Oid> {
    if rev == "HEAD" {
        return repo.refs().resolve("HEAD").ok();
    }
    if let Ok(oid) = Oid::from_hex(rev)
        && repo.get_object(&oid).is_ok()
    {
        return Some(oid);
    }
    for candidate in [
        rev.to_string(),
        format!("refs/heads/{rev}"),
        format!("refs/tags/{rev}"),
    ] {
        if let Ok(oid) = repo.refs().resolve(&candidate) {
            return Some(oid);
        }
    }
    None
}

pub(crate) fn load_commit(repo: &Repository, oid: &Oid) -> Option<Commit> {
    let obj = repo.get_object(oid).ok()?;
    if obj.kind != ObjectKind::Commit {
        return None;
    }
    Commit::decode(&obj.payload).ok()
}

pub(crate) fn load_tree(repo: &Repository, oid: &Oid) -> Option<arks_object::Tree> {
    let obj = repo.get_object(oid).ok()?;
    if obj.kind != ObjectKind::Tree {
        return None;
    }
    arks_object::Tree::decode(&obj.payload, repo.oid_kind()).ok()
}

pub(crate) fn load_blob(repo: &Repository, oid: &Oid) -> Option<Vec<u8>> {
    let obj = repo.get_object(oid).ok()?;
    if obj.kind != ObjectKind::Blob {
        return None;
    }
    Some(obj.payload)
}

/// Badge for commits that carry a signature header. The Web UI does not verify
/// signatures cryptographically yet, so it must never claim "Verified".
pub(crate) const SIG_BADGE_UNVERIFIED: &str = "<span class=\"badge\" title=\"A signature header is present; arks does not verify it yet.\">Signed (unverified)</span>";

/// Returns true when the commit carries a `gpgsig` header. Presence only; no verification.
pub(crate) fn commit_has_sig(commit: &Commit) -> bool {
    commit.gpgsig.is_some()
}

#[cfg(test)]
mod sig_badge_honesty_tests {
    #[test]
    fn signature_badge_never_claims_verified() {
        let badge = super::SIG_BADGE_UNVERIFIED;
        assert!(badge.contains("Signed (unverified)"));
        assert!(!badge.contains(">Verified<"));
        assert!(!badge.contains("badge-green"));
    }
}

pub(crate) fn collect_recent_commits(
    repo: &Repository,
    start: Oid,
    limit: usize,
) -> Vec<(Oid, Commit)> {
    let mut out = Vec::new();
    let mut visited = HashSet::new();
    let mut cur = Some(start);
    while let Some(oid) = cur {
        if out.len() >= limit || !visited.insert(oid) {
            break;
        }
        let Some(commit) = load_commit(repo, &oid) else {
            break;
        };
        let next = commit.parents.first().copied();
        out.push((oid, commit));
        cur = next;
    }
    out
}

/// Format a Unix timestamp as human-readable UTC (`YYYY-MM-DD HH:MM UTC`) plus relative age.
pub(crate) fn format_timestamp(ts: i64) -> String {
    if ts <= 0 {
        return "1970-01-01 00:00 UTC".into();
    }
    let secs_per_day = 86_400i64;
    let z = ts.div_euclid(secs_per_day) + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    let rem = ts.rem_euclid(secs_per_day);
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;

    let now = store::now_unix();
    let rel = if now >= ts {
        let diff = now - ts;
        if diff < 60 {
            "just now".into()
        } else if diff < 3600 {
            format!("{}m ago", diff / 60)
        } else if diff < 86_400 {
            format!("{}h ago", diff / 3600)
        } else {
            format!("{}d ago", diff / 86_400)
        }
    } else {
        "upcoming".into()
    };
    format!("{year:04}-{m:02}-{d:02} {hour:02}:{min:02} UTC ({rel})")
}

#[cfg(test)]
mod tests {
    use super::*;
    use arks_object::{RawObject, Signature, Tree, TreeEntry, TreeMode};
    use arks_store::ObjectStore as _;

    #[test]
    fn split_rev_and_path_resolves_longest_matching_slash_branch() {
        let dir = tempfile::tempdir().unwrap();
        let bare = init_bare_repo(dir.path(), "demo", "Demo").unwrap();
        let mut repo = Repository::open(&bare).unwrap();
        let fmt = repo.object_format();
        let blob = repo
            .store_mut()
            .put(
                fmt,
                &RawObject::new(ObjectKind::Blob, b"fn main() {}\n".to_vec()),
            )
            .unwrap();
        let tree = Tree::new(vec![TreeEntry {
            mode: TreeMode::File,
            name: "README.md".into(),
            oid: blob,
        }])
        .unwrap();
        let tree_oid = repo
            .store_mut()
            .put(
                fmt,
                &RawObject::new(ObjectKind::Tree, tree.encode().unwrap()),
            )
            .unwrap();
        let sig = Signature {
            name: "dev".into(),
            email: "dev@example.invalid".into(),
            timestamp: 1_700_000_000,
            timezone: "+0000".into(),
        };
        let commit = Commit {
            tree: tree_oid,
            parents: Vec::new(),
            author: sig.clone(),
            committer: sig,
            gpgsig: None,
            message: "init\n".into(),
        };
        let oid = repo
            .store_mut()
            .put(
                fmt,
                &RawObject::new(ObjectKind::Commit, commit.encode().unwrap()),
            )
            .unwrap();
        repo.refs_mut()
            .update("refs/heads/main", &oid, None)
            .unwrap();
        repo.refs_mut()
            .update("refs/heads/feature/foo", &oid, None)
            .unwrap();
        repo.refs_mut()
            .update("refs/heads/arks/stack/abcd1234", &oid, None)
            .unwrap();

        assert_eq!(
            split_rev_and_path(&repo, "feature/foo/src/lib.rs"),
            ("feature/foo", "src/lib.rs")
        );
        assert_eq!(
            split_rev_and_path(&repo, "arks/stack/abcd1234/README.md"),
            ("arks/stack/abcd1234", "README.md")
        );
        assert_eq!(
            split_rev_and_path(&repo, "feature/foo"),
            ("feature/foo", "")
        );
        assert_eq!(
            split_rev_and_path(&repo, "main/src/lib.rs"),
            ("main", "src/lib.rs")
        );
    }
}
