//! Unified strict-CSP document shell (`PageShell`) shared across single-repo,
//! multi-repo root dashboard, minimal auth pages, and `v2.0` Kinetic extensions.
//!
//! Automatically emits `<meta name="arks-mount">` and `<meta name="arks-csrf">`,
//! renders authenticated session controls natively (eliminating post-render HTML
//! string replacement), and switches cleanly to fragment responses on HTMX partial requests.

use crate::http::HttpResponse;
use crate::web::core::ctx::UiCtx;
use crate::web::core::html::{Attr, HtmlBuf, Render, TrustedHtml};
use crate::web::core::route::AppRoute;
use crate::web::ui::components::{Badge, BadgeTone, Form, TextInput};

/// Strict CSP header enforced on every Web UI HTML response (zero inline style/script).
pub const STRICT_WEB_UI_CSP: &str = crate::web::core::headers::WEB_UI_CSP;

/// Standard forge navigation tab identifiers (plus `Custom` for `v2.0` tabs like `Graph`/`Stacks`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepoTab {
    Code,
    Issues,
    Pulls,
    Actions,
    Projects,
    Wiki,
    Security,
    Insights,
    Settings,
    Custom(&'static str),
}

impl RepoTab {
    pub(crate) fn from_legacy(tab: crate::web_ui::ActiveTab) -> Self {
        match tab {
            crate::web_ui::ActiveTab::Code => Self::Code,
            crate::web_ui::ActiveTab::Issues => Self::Issues,
            crate::web_ui::ActiveTab::Pulls => Self::Pulls,
            crate::web_ui::ActiveTab::Actions => Self::Actions,
            crate::web_ui::ActiveTab::Projects => Self::Projects,
            crate::web_ui::ActiveTab::Wiki => Self::Wiki,
            crate::web_ui::ActiveTab::Security => Self::Security,
            crate::web_ui::ActiveTab::Insights => Self::Insights,
            crate::web_ui::ActiveTab::Settings => Self::Settings,
        }
    }
}

/// View-model projection for the repository chrome header (decoupled from legacy `web_ui`).
#[derive(Debug, Clone)]
pub struct RepoHeaderView<'a> {
    pub name: &'a str,
    pub description: &'a str,
    pub default_branch: &'a str,
    pub branch_count: usize,
    pub tag_count: usize,
    pub open_pr_count: usize,
    pub clone_url: &'a str,
}

impl<'a> RepoHeaderView<'a> {
    pub(crate) fn from_legacy(ctx: &'a crate::web_ui::RepoContext) -> Self {
        let open_pr_count = ctx
            .branches
            .iter()
            .filter(|(b, _)| b != &ctx.default_branch)
            .count();
        Self {
            name: &ctx.name,
            description: &ctx.description,
            default_branch: &ctx.default_branch,
            branch_count: ctx.branches.len(),
            tag_count: ctx.tags.len(),
            open_pr_count,
            clone_url: &ctx.clone_url,
        }
    }
}

/// Additional navigation tab (used by `v2.0` extensions such as `Graph` and `Stacks`).
#[derive(Debug, Clone, Copy)]
pub struct NavTab<'a> {
    pub label: &'a str,
    pub href: &'a str,
    pub active: bool,
    pub counter: Option<usize>,
}

/// Top-level layout chrome variant rendered by [`respond_page`].
pub enum ShellKind<'a> {
    /// Repository forge chrome (topbar, clone popover, 9 standard tabs + optional `extra_tabs`).
    Repo {
        header: RepoHeaderView<'a>,
        tab: RepoTab,
        extra_tabs: &'a [NavTab<'a>],
    },
    /// Multi-repo server dashboard chrome (`arks serve --root`).
    MultiRepoRoot { repo_count: Option<usize> },
    /// Minimal centered authentication shell (`/login`, `/register`).
    MinimalAuth,
}

/// Typed page descriptor rendered into a full document or HTMX partial.
pub struct Page<'a, M: Render> {
    pub status: u16,
    pub title: &'a str,
    pub description: &'a str,
    pub shell: ShellKind<'a>,
    pub main: M,
    pub extra_css: &'a [&'a str],
    pub extra_js: &'a [&'a str],
}

/// Build an HTML [`HttpResponse`] with mandatory strict CSP and security headers.
pub fn respond_html(status: u16, html: String) -> HttpResponse {
    HttpResponse {
        status,
        content_type: "text/html; charset=utf-8".into(),
        body: html.into_bytes(),
        www_authenticate: None,
        extra_headers: crate::web::core::headers::html_security_headers(false),
    }
}

/// Build an HTML partial fragment [`HttpResponse`] for HTMX swap targets.
pub fn respond_partial(status: u16, fragment: impl Render) -> HttpResponse {
    let mut buf = HtmlBuf::with_capacity(512);
    fragment.render_to(&mut buf);
    HttpResponse {
        status,
        content_type: "text/html; charset=utf-8".into(),
        body: buf.finish().into_bytes(),
        www_authenticate: None,
        extra_headers: crate::web::core::headers::html_security_headers(false),
    }
}

/// Render [`Page`] as either an HTMX main-content partial or a full strict-CSP HTML5 document.
pub fn respond_page<C: UiCtx + ?Sized, M: Render>(ctx: &C, page: Page<'_, M>) -> HttpResponse {
    let mut resp = if ctx.htmx().wants_main_partial() {
        respond_partial(page.status, |b: &mut HtmlBuf| {
            b.el("div", &[Attr::Id("main-content")], |m: &mut HtmlBuf| {
                page.main.render_to(m);
            });
        })
    } else {
        let mut out = HtmlBuf::with_capacity(4096);
        out.raw_trusted(TrustedHtml::from_static("<!doctype html>\n"));
        out.el(
            "html",
            &[Attr::Lang("en"), Attr::Data("theme", "dark")],
            |doc: &mut HtmlBuf| {
                render_head(ctx, &page, doc);
                render_body(ctx, &page, doc);
            },
        );
        respond_html(page.status, out.finish())
    };
    resp.extra_headers
        .extend(crate::web::core::headers::html_cache_headers(
            ctx.session().is_some(),
        ));
    resp
}

fn render_head<C: UiCtx + ?Sized, M: Render>(ctx: &C, page: &Page<'_, M>, out: &mut HtmlBuf) {
    out.el("head", &[], |h: &mut HtmlBuf| {
        h.void_el("meta", &[Attr::Charset("utf-8")]);
        h.void_el(
            "meta",
            &[
                Attr::Name("viewport"),
                Attr::Content("width=device-width,initial-scale=1"),
            ],
        );
        h.el("title", &[], page.title);
        h.void_el(
            "meta",
            &[Attr::Property("og:title"), Attr::Content(page.title)],
        );
        if !page.description.is_empty() {
            h.void_el(
                "meta",
                &[
                    Attr::Property("og:description"),
                    Attr::Content(page.description),
                ],
            );
        }
        // Client-side progressive enhancement reads mount prefix and CSRF token from meta tags.
        h.void_el(
            "meta",
            &[
                Attr::Name("arks-mount"),
                Attr::Content(ctx.mount().as_str()),
            ],
        );
        h.void_el(
            "meta",
            &[
                Attr::Name("htmx-config"),
                Attr::Content(r#"{"includeIndicatorStyles":false}"#),
            ],
        );
        if let Some(tok) = ctx.csrf_token() {
            h.void_el("meta", &[Attr::Name("arks-csrf"), Attr::Content(tok)]);
        }
        if matches!(page.shell, ShellKind::Repo { .. }) {
            let atom_href = ctx.path("/commits.atom");
            h.void_el(
                "link",
                &[
                    Attr::Rel("alternate"),
                    Attr::Type("application/atom+xml"),
                    Attr::Title("Commits"),
                    Attr::Href(&atom_href),
                ],
            );
        }
        let favicon_href = crate::web::core::assets::core_asset_url("/favicon.svg");
        let diff_css_href = crate::web::core::assets::core_asset_url("/assets/diff2html.min.css");
        let style_href = crate::web::core::assets::core_asset_url("/style.css");
        let htmx_src = crate::web::core::assets::core_asset_url("/assets/htmx.min.js");
        let diff_js_src = crate::web::core::assets::core_asset_url("/assets/diff2html.min.js");
        let app_js_src = crate::web::core::assets::core_asset_url("/assets/app.js");

        h.void_el(
            "link",
            &[
                Attr::Rel("icon"),
                Attr::Type("image/svg+xml"),
                Attr::Href(favicon_href),
            ],
        );
        h.void_el(
            "link",
            &[Attr::Rel("stylesheet"), Attr::Href(diff_css_href)],
        );
        h.void_el("link", &[Attr::Rel("stylesheet"), Attr::Href(style_href)]);
        for css in page.extra_css {
            h.void_el("link", &[Attr::Rel("stylesheet"), Attr::Href(css)]);
        }
        h.el("script", &[Attr::Src(htmx_src), Attr::Defer], ());
        h.el("script", &[Attr::Src(diff_js_src), Attr::Defer], ());
        h.el("script", &[Attr::Src(app_js_src), Attr::Defer], ());
        for js in page.extra_js {
            h.el("script", &[Attr::Src(js), Attr::Defer], ());
        }
    });
}

fn render_body<C: UiCtx + ?Sized, M: Render>(ctx: &C, page: &Page<'_, M>, out: &mut HtmlBuf) {
    out.el(
        "body",
        &[Attr::Hx("boost", "true")],
        |b: &mut HtmlBuf| match &page.shell {
            ShellKind::Repo {
                header,
                tab,
                extra_tabs,
            } => {
                render_repo_header(ctx, header, *tab, extra_tabs, b);
                b.el("main", &[Attr::Id("main-content")], |m: &mut HtmlBuf| {
                    page.main.render_to(m);
                });
                render_cmd_modal(ctx, header, b);
            }
            ShellKind::MultiRepoRoot { repo_count } => {
                render_root_header(ctx, *repo_count, b);
                b.el(
                    "main",
                    &[Attr::Id("main-content"), Attr::Class("mr-main")],
                    |m: &mut HtmlBuf| page.main.render_to(m),
                );
            }
            ShellKind::MinimalAuth => {
                b.el(
                    "main",
                    &[Attr::Id("main-content"), Attr::Class("mr-auth-main")],
                    |m: &mut HtmlBuf| page.main.render_to(m),
                );
            }
        },
    );
}

fn render_auth_controls<C: UiCtx + ?Sized>(ctx: &C, out: &mut HtmlBuf) {
    if let Some(session) = ctx.session() {
        let handle = format!("@{}", session.username);
        Badge::new(&handle, BadgeTone::Green).render_to(out);
        let logout_action = ctx.url(AppRoute::Logout);
        Form::post(ctx, &logout_action, "u-inline-form", |f: &mut HtmlBuf| {
            f.el(
                "button",
                &[Attr::Class("btn"), Attr::Type("submit")],
                "Sign out",
            );
        })
        .render_to(out);
    } else {
        let login_href = ctx.url(AppRoute::Login);
        out.el(
            "a",
            &[Attr::Class("btn"), Attr::Href(&login_href)],
            "Sign in",
        );
    }
}

fn render_repo_header<C: UiCtx + ?Sized>(
    ctx: &C,
    header: &RepoHeaderView<'_>,
    active_tab: RepoTab,
    extra_tabs: &[NavTab<'_>],
    out: &mut HtmlBuf,
) {
    let arks_clone = format!("arks clone {}", header.clone_url);
    let git_clone = format!("git clone {}", header.clone_url);
    let home_href = ctx.url(AppRoute::Home);
    let notif_href = ctx.url(AppRoute::Notifications);
    let rel_href = ctx.url(AppRoute::Releases);

    out.el("header", &[Attr::Class("topbar")], |h: &mut HtmlBuf| {
        h.el(
            "div",
            &[Attr::Class("topbar-inner")],
            |inner: &mut HtmlBuf| {
                inner.el("div", &[Attr::Class("repo-head")], |rh: &mut HtmlBuf| {
                    rh.el("div", &[Attr::Class("repo-title")], |rt: &mut HtmlBuf| {
                        rt.void_el(
                            "img",
                            &[
                                Attr::Src("/favicon.svg"),
                                Attr::Width("26"),
                                Attr::Height("26"),
                                Attr::Alt("arks"),
                            ],
                        );
                        rt.el("a", &[Attr::Href(&home_href)], header.name);
                        Badge::new("arks serve", BadgeTone::Neutral).render_to(rt);
                        Badge::new("HTMX v2", BadgeTone::Green).render_to(rt);
                    });
                    rh.el("div", &[Attr::Class("head-actions")], |ha: &mut HtmlBuf| {
                        ha.el(
                            "button",
                            &[
                                Attr::Type("button"),
                                Attr::Class("btn"),
                                Attr::Data("action", "open-cmd"),
                            ],
                            "Search / ⌘K",
                        );
                        ha.el(
                            "a",
                            &[Attr::Class("btn"), Attr::Href(&notif_href)],
                            "Notifications",
                        );
                        ha.el(
                            "a",
                            &[Attr::Class("btn"), Attr::Href(&rel_href)],
                            "Releases",
                        );
                        render_auth_controls(ctx, ha);
                        ha.el("details", &[Attr::Class("popover")], |pop: &mut HtmlBuf| {
                            pop.el("summary", &[Attr::Class("btn btn-primary")], "<> Code ▾");
                            pop.el(
                                "div",
                                &[Attr::Class("popover-panel right")],
                                |panel: &mut HtmlBuf| {
                                    panel.el(
                                        "div",
                                        &[Attr::Class("popover-head")],
                                        "Clone repository",
                                    );
                                    panel.el(
                                        "div",
                                        &[Attr::Class("u-stack u-gap-2 u-pad-sm")],
                                        |box_el: &mut HtmlBuf| {
                                            box_el.el(
                                                "div",
                                                &[Attr::Class("btn-group")],
                                                |bg: &mut HtmlBuf| {
                                                    bg.el(
                                                        "button",
                                                        &[
                                                            Attr::Type("button"),
                                                            Attr::Class("btn active"),
                                                            Attr::Data("clone-cmd", &arks_clone),
                                                        ],
                                                        "arks",
                                                    );
                                                    bg.el(
                                                        "button",
                                                        &[
                                                            Attr::Type("button"),
                                                            Attr::Class("btn"),
                                                            Attr::Data("clone-cmd", &git_clone),
                                                        ],
                                                        "git",
                                                    );
                                                },
                                            );
                                            box_el.el(
                                                "div",
                                                &[Attr::Class("u-flex u-gap-1 u-items-center")],
                                                |row: &mut HtmlBuf| {
                                                    row.el(
                                                        "code",
                                                        &[
                                                            Attr::Id("clone-cmd-text"),
                                                            Attr::Class("input u-grow u-truncate"),
                                                        ],
                                                        &arks_clone,
                                                    );
                                                    row.el(
                                                        "button",
                                                        &[
                                                            Attr::Type("button"),
                                                            Attr::Class("btn"),
                                                            Attr::Data(
                                                                "copy-target",
                                                                "clone-cmd-text",
                                                            ),
                                                        ],
                                                        "Copy",
                                                    );
                                                },
                                            );
                                        },
                                    );
                                },
                            );
                        });
                        ha.el(
                            "button",
                            &[
                                Attr::Type("button"),
                                Attr::Class("btn"),
                                Attr::Data("action", "toggle-theme"),
                            ],
                            "Theme",
                        );
                    });
                });

                let tabs: [(RepoTab, &str, String, Option<usize>); 9] = [
                    (RepoTab::Code, "Code", ctx.url(AppRoute::Home), None),
                    (
                        RepoTab::Issues,
                        "Issues",
                        ctx.url(AppRoute::Issues {
                            state: None,
                            label: None,
                        }),
                        None,
                    ),
                    (
                        RepoTab::Pulls,
                        "Pull Requests",
                        ctx.url(AppRoute::Pulls),
                        Some(header.open_pr_count),
                    ),
                    (
                        RepoTab::Actions,
                        "Actions",
                        ctx.url(AppRoute::Actions),
                        None,
                    ),
                    (
                        RepoTab::Projects,
                        "Projects",
                        ctx.url(AppRoute::Projects),
                        None,
                    ),
                    (
                        RepoTab::Wiki,
                        "Wiki",
                        ctx.url(AppRoute::Wiki { slug: None }),
                        None,
                    ),
                    (
                        RepoTab::Security,
                        "Security",
                        ctx.url(AppRoute::Security),
                        None,
                    ),
                    (
                        RepoTab::Insights,
                        "Insights",
                        ctx.url(AppRoute::Insights),
                        None,
                    ),
                    (
                        RepoTab::Settings,
                        "Settings",
                        ctx.url(AppRoute::Settings { section: None }),
                        None,
                    ),
                ];
                inner.el("nav", &[Attr::Class("tabs")], |nav: &mut HtmlBuf| {
                    for (tab_id, label, href, count) in &tabs {
                        let cls = if *tab_id == active_tab {
                            "tab active"
                        } else {
                            "tab"
                        };
                        nav.el(
                            "a",
                            &[Attr::Class(cls), Attr::Href(href)],
                            |a: &mut HtmlBuf| {
                                a.text(label);
                                if let Some(n) = count {
                                    a.text(" ");
                                    a.el("span", &[Attr::Class("counter")], *n);
                                }
                            },
                        );
                    }
                    for ext in extra_tabs {
                        let cls = if ext.active { "tab active" } else { "tab" };
                        nav.el(
                            "a",
                            &[Attr::Class(cls), Attr::Href(ext.href)],
                            |a: &mut HtmlBuf| {
                                a.text(ext.label);
                                if let Some(n) = ext.counter {
                                    a.text(" ");
                                    a.el("span", &[Attr::Class("counter")], n);
                                }
                            },
                        );
                    }
                });
            },
        );
    });
}

fn render_root_header<C: UiCtx + ?Sized>(ctx: &C, repo_count: Option<usize>, out: &mut HtmlBuf) {
    let search_href = ctx.url(AppRoute::Search);
    let reg_href = ctx.url(AppRoute::Register);
    out.el("header", &[Attr::Class("mr-header")], |h: &mut HtmlBuf| {
        h.el(
            "div",
            &[Attr::Class("mr-header-inner")],
            |inner: &mut HtmlBuf| {
                inner.el("div", &[Attr::Class("mr-brand")], |brand: &mut HtmlBuf| {
                    brand.void_el(
                        "img",
                        &[
                            Attr::Src("/favicon.svg"),
                            Attr::Width("24"),
                            Attr::Height("24"),
                            Attr::Alt("arks"),
                        ],
                    );
                    brand.el("a", &[Attr::Href("/")], |a: &mut HtmlBuf| {
                        a.el("strong", &[], "arks Multi-Repo Forge");
                    });
                    if let Some(count) = repo_count {
                        let label = format!("{count} repos");
                        Badge::new(&label, BadgeTone::Green).render_to(brand);
                    }
                    brand.el(
                        "a",
                        &[Attr::Class("muted"), Attr::Href(&search_href)],
                        "Search",
                    );
                    brand.el(
                        "a",
                        &[Attr::Class("muted"), Attr::Href("/healthz")],
                        "Health",
                    );
                });
                Form::get(&search_href, "mr-search-form", |f: &mut HtmlBuf| {
                    TextInput::search("q", "", "Search across repos...").render_to(f);
                    f.el(
                        "button",
                        &[Attr::Class("btn"), Attr::Type("submit")],
                        "Search",
                    );
                })
                .render_to(inner);
                inner.el(
                    "div",
                    &[Attr::Class("mr-auth-actions")],
                    |auth: &mut HtmlBuf| {
                        render_auth_controls(ctx, auth);
                        if ctx.session().is_none() {
                            auth.el(
                                "a",
                                &[Attr::Class("btn"), Attr::Href(&reg_href)],
                                "Register",
                            );
                        }
                        auth.el(
                            "button",
                            &[
                                Attr::Type("button"),
                                Attr::Class("btn"),
                                Attr::Data("action", "toggle-theme"),
                            ],
                            "Theme",
                        );
                    },
                );
            },
        );
    });
}

fn render_cmd_modal<C: UiCtx + ?Sized>(ctx: &C, header: &RepoHeaderView<'_>, out: &mut HtmlBuf) {
    let commits_href = ctx.url(AppRoute::Commits {
        rev: Some(header.default_branch),
    });
    let items: Vec<(&str, String, String)> = vec![
        ("Code & File Tree", ctx.url(AppRoute::Home), "/".into()),
        ("Commits History", commits_href, "/commits".into()),
        (
            "Branches",
            ctx.url(AppRoute::Branches),
            header.branch_count.to_string(),
        ),
        (
            "Tags",
            ctx.url(AppRoute::Tags),
            header.tag_count.to_string(),
        ),
        (
            "Releases & Assets",
            ctx.url(AppRoute::Releases),
            "/releases".into(),
        ),
        (
            "New Pull Request",
            ctx.url(AppRoute::PullNew),
            "/pulls/new".into(),
        ),
        (
            "Notifications (@mentions)",
            ctx.url(AppRoute::Notifications),
            "/notifications".into(),
        ),
        (
            "Compare Branches",
            ctx.url(AppRoute::Compare { spec: None }),
            "/compare".into(),
        ),
        (
            "Actions & Workflows",
            ctx.url(AppRoute::Actions),
            "/actions".into(),
        ),
        (
            "Security & Signatures",
            ctx.url(AppRoute::Security),
            "/security".into(),
        ),
        (
            "Insights & Contributors",
            ctx.url(AppRoute::Insights),
            "/insights".into(),
        ),
        (
            "Repository Settings",
            ctx.url(AppRoute::Settings { section: None }),
            "/settings".into(),
        ),
        (
            "Webhooks (HMAC-SHA256)",
            ctx.url(AppRoute::Settings {
                section: Some("webhooks"),
            }),
            "/settings/webhooks".into(),
        ),
        (
            "Branch Protection Rules",
            ctx.url(AppRoute::Settings {
                section: Some("branches"),
            }),
            "/settings/branches".into(),
        ),
        (
            "SSH Keys",
            ctx.url(AppRoute::Settings {
                section: Some("keys"),
            }),
            "/settings/keys".into(),
        ),
        (
            "Personal Access Tokens",
            ctx.url(AppRoute::Settings {
                section: Some("tokens"),
            }),
            "/settings/tokens".into(),
        ),
    ];

    out.el(
        "div",
        &[Attr::Id("cmd-modal"), Attr::Class("cmd-backdrop")],
        |bg: &mut HtmlBuf| {
            bg.el("div", &[Attr::Class("cmd-dialog")], |dlg: &mut HtmlBuf| {
                dlg.el(
                    "div",
                    &[Attr::Class("popover-head u-flex u-between u-items-center")],
                    |hd: &mut HtmlBuf| {
                        hd.el("span", &[], "Quick Jump (⌘K)");
                        hd.el(
                            "button",
                            &[
                                Attr::Type("button"),
                                Attr::Class("btn"),
                                Attr::Data("action", "close-cmd"),
                            ],
                            "ESC",
                        );
                    },
                );
                for (label, href, hint) in &items {
                    dlg.el(
                        "a",
                        &[Attr::Class("cmd-item"), Attr::Href(href)],
                        |item: &mut HtmlBuf| {
                            item.el("span", &[], *label);
                            item.el("span", &[Attr::Class("muted")], hint);
                        },
                    );
                }
            });
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::HttpRequest;
    use crate::web::core::ctx::{MountPrefix, RequestCtx, SessionCtx, UserRole};

    fn sample_header() -> RepoHeaderView<'static> {
        RepoHeaderView {
            name: "alpha",
            description: "Demo <repo>",
            default_branch: "main",
            branch_count: 2,
            tag_count: 1,
            open_pr_count: 1,
            clone_url: "http://127.0.0.1:8080/alpha.git",
        }
    }

    #[test]
    fn repo_shell_emits_strict_csp_mount_meta_and_zero_inline_styles() {
        let req = HttpRequest::new("GET", "/issues", "", Vec::new());
        let ctx = RequestCtx::new(&req, MountPrefix::new("alpha")).with_session(Some(SessionCtx {
            username: "alice".into(),
            role: UserRole::Admin,
            csrf_token: "csrf_xyz".into(),
        }));
        let resp = respond_page(
            &ctx,
            Page {
                status: 200,
                title: "Issues — alpha",
                description: "Demo <repo>",
                shell: ShellKind::Repo {
                    header: sample_header(),
                    tab: RepoTab::Issues,
                    extra_tabs: &[],
                },
                main: "Hello <world>",
                extra_css: &[],
                extra_js: &[],
            },
        );
        assert_eq!(resp.status, 200);
        let html = String::from_utf8(resp.body).unwrap();
        assert!(html.contains("name=\"arks-mount\" content=\"/alpha\""));
        assert!(html.contains("name=\"arks-csrf\" content=\"csrf_xyz\""));
        assert!(html.contains("href=\"/alpha/issues\""));
        assert!(html.contains("action=\"/alpha/logout\""));
        assert!(html.contains("name=\"_csrf\" value=\"csrf_xyz\""));
        assert!(html.contains("Hello &lt;world&gt;"));
        assert!(
            !html.contains("style=\""),
            "inline style must never appear in PageShell"
        );
    }

    #[test]
    fn htmx_partial_request_returns_fragment_without_doctype() {
        let req = HttpRequest::new("GET", "/issues", "", Vec::new())
            .with_header("HX-Request", "true")
            .with_header("HX-Target", "main-content");
        let ctx = RequestCtx::new(&req, MountPrefix::root());
        let resp = respond_page(
            &ctx,
            Page {
                status: 200,
                title: "Issues",
                description: "",
                shell: ShellKind::Repo {
                    header: sample_header(),
                    tab: RepoTab::Issues,
                    extra_tabs: &[],
                },
                main: "Partial body",
                extra_css: &[],
                extra_js: &[],
            },
        );
        let html = String::from_utf8(resp.body).unwrap();
        assert!(!html.contains("<!doctype html>"));
        assert!(html.contains("id=\"main-content\""));
        assert!(html.contains("Partial body"));
    }
}
