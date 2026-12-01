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
use crate::web::ui::components::{Badge, BadgeTone, Form};
use crate::web::ui::icons::{Icon, IconSize, icon_sized};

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

/// Additional navigation tab (used by `v2.0` extensions such as `Kinetic`).
#[derive(Debug, Clone, Copy)]
pub struct NavTab<'a> {
    pub label: &'a str,
    pub href: &'a str,
    pub active: bool,
    pub counter: Option<usize>,
    pub icon: Option<Icon>,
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
        h.void_el(
            "meta",
            &[Attr::Name("color-scheme"), Attr::Content("light dark")],
        );
        h.void_el(
            "meta",
            &[Attr::Name("theme-color"), Attr::Content("#0a0a0a")],
        );
        // Synchronous external FOUC-free theme initializer (CSP script-src 'self', W-5).
        let theme_init_src = crate::web::core::assets::core_asset_url("/assets/theme-init.js");
        h.el("script", &[Attr::Src(theme_init_src)], ());
        h.el("title", &[], page.title);
        if !page.description.is_empty() {
            h.void_el(
                "meta",
                &[Attr::Name("description"), Attr::Content(page.description)],
            );
        }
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
        if crate::web::core::pwa::pwa_enabled() {
            h.void_el(
                "link",
                &[Attr::Rel("manifest"), Attr::Href("/manifest.webmanifest")],
            );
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
    out.el("body", &[Attr::Hx("boost", "true")], |b: &mut HtmlBuf| {
        // WCAG 2.4.1 bypass block skip link.
        b.el(
            "a",
            &[Attr::Class("skip-link"), Attr::Href("#main-content")],
            "Skip to main content",
        );
        match &page.shell {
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
        }
        // WCAG 4.1.3 status live region for client-side toasts and copy feedback.
        b.el(
            "div",
            &[
                Attr::Id("arks-toast"),
                Attr::Class("toast-region"),
                Attr::Role("status"),
                Attr::Aria("live", "polite"),
                Attr::Aria("atomic", "true"),
            ],
            (),
        );
    });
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
                |btn: &mut HtmlBuf| {
                    icon_sized(Icon::LogOut, IconSize::Sm).render_to(btn);
                    btn.text("Sign out");
                },
            );
        })
        .render_to(out);
    } else {
        let login_href = ctx.url(AppRoute::Login);
        out.el(
            "a",
            &[Attr::Class("btn"), Attr::Href(&login_href)],
            |a: &mut HtmlBuf| {
                icon_sized(Icon::User, IconSize::Sm).render_to(a);
                a.text("Sign in");
            },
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
                        rt.el(
                            "a",
                            &[
                                Attr::Class("brand-mark"),
                                Attr::Href("/"),
                                Attr::Aria("label", "arks home"),
                            ],
                            |bm: &mut HtmlBuf| {
                                icon_sized(Icon::Arks, IconSize::Brand).render_to(bm);
                                bm.el("span", &[], "arks");
                            },
                        );
                        rt.el(
                            "span",
                            &[Attr::Class("brand-sep"), Attr::Aria("hidden", "true")],
                            "/",
                        );
                        rt.el("a", &[Attr::Href(&home_href)], header.name);
                    });
                    rh.el("div", &[Attr::Class("head-actions")], |ha: &mut HtmlBuf| {
                        ha.el(
                            "button",
                            &[
                                Attr::Type("button"),
                                Attr::Class("btn"),
                                Attr::Data("action", "open-cmd"),
                                Attr::Aria("label", "Open command palette"),
                            ],
                            |btn: &mut HtmlBuf| {
                                icon_sized(Icon::Search, IconSize::Sm).render_to(btn);
                                btn.text("Search");
                            },
                        );
                        ha.el(
                            "a",
                            &[
                                Attr::Class("btn"),
                                Attr::Href(&notif_href),
                                Attr::Aria("label", "Notifications"),
                            ],
                            |a: &mut HtmlBuf| {
                                icon_sized(Icon::Bell, IconSize::Sm).render_to(a);
                                a.text("Notifications");
                            },
                        );
                        ha.el(
                            "a",
                            &[Attr::Class("btn"), Attr::Href(&rel_href)],
                            |a: &mut HtmlBuf| {
                                icon_sized(Icon::Tag, IconSize::Sm).render_to(a);
                                a.text("Releases");
                            },
                        );
                        render_auth_controls(ctx, ha);
                        ha.el("details", &[Attr::Class("popover")], |pop: &mut HtmlBuf| {
                            pop.el(
                                "summary",
                                &[Attr::Class("btn btn-primary")],
                                |s: &mut HtmlBuf| {
                                    icon_sized(Icon::Code, IconSize::Sm).render_to(s);
                                    s.text("Code");
                                    icon_sized(Icon::ChevronDown, IconSize::Xs).render_to(s);
                                },
                            );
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
                                                        |btn: &mut HtmlBuf| {
                                                            icon_sized(Icon::Copy, IconSize::Sm)
                                                                .render_to(btn);
                                                            btn.text("Copy");
                                                        },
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
                                Attr::Aria("label", "Toggle color theme"),
                            ],
                            |btn: &mut HtmlBuf| {
                                icon_sized(Icon::Sun, IconSize::Sm).render_to(btn);
                                btn.text("Theme");
                            },
                        );
                    });
                });

                let tabs: [(RepoTab, Icon, &str, String, Option<usize>); 9] = [
                    (
                        RepoTab::Code,
                        Icon::Code,
                        "Code",
                        ctx.url(AppRoute::Home),
                        None,
                    ),
                    (
                        RepoTab::Issues,
                        Icon::CircleDot,
                        "Issues",
                        ctx.url(AppRoute::Issues {
                            state: None,
                            label: None,
                        }),
                        None,
                    ),
                    (
                        RepoTab::Pulls,
                        Icon::GitPullRequest,
                        "Pull Requests",
                        ctx.url(AppRoute::Pulls),
                        Some(header.open_pr_count),
                    ),
                    (
                        RepoTab::Actions,
                        Icon::CirclePlay,
                        "Actions",
                        ctx.url(AppRoute::Actions),
                        None,
                    ),
                    (
                        RepoTab::Projects,
                        Icon::SquareKanban,
                        "Projects",
                        ctx.url(AppRoute::Projects),
                        None,
                    ),
                    (
                        RepoTab::Wiki,
                        Icon::BookOpen,
                        "Wiki",
                        ctx.url(AppRoute::Wiki { slug: None }),
                        None,
                    ),
                    (
                        RepoTab::Security,
                        Icon::Shield,
                        "Security",
                        ctx.url(AppRoute::Security),
                        None,
                    ),
                    (
                        RepoTab::Insights,
                        Icon::ChartColumn,
                        "Insights",
                        ctx.url(AppRoute::Insights),
                        None,
                    ),
                    (
                        RepoTab::Settings,
                        Icon::Settings,
                        "Settings",
                        ctx.url(AppRoute::Settings { section: None }),
                        None,
                    ),
                ];
                inner.el(
                    "nav",
                    &[
                        Attr::Class("tabs"),
                        Attr::Aria("label", "Repository navigation"),
                    ],
                    |nav: &mut HtmlBuf| {
                        for (tab_id, tab_icon, label, href, count) in &tabs {
                            let is_active = *tab_id == active_tab;
                            let cls = if is_active { "tab active" } else { "tab" };
                            let mut attrs: Vec<Attr<'_>> = vec![Attr::Class(cls), Attr::Href(href)];
                            if is_active {
                                attrs.push(Attr::Aria("current", "page"));
                            }
                            nav.el("a", &attrs, |a: &mut HtmlBuf| {
                                icon_sized(*tab_icon, IconSize::Md).render_to(a);
                                a.text(label);
                                if let Some(n) = count {
                                    a.text(" ");
                                    a.el("span", &[Attr::Class("counter")], *n);
                                }
                            });
                        }
                        for ext in extra_tabs {
                            let cls = if ext.active {
                                "tab tab-kinetic active"
                            } else {
                                "tab tab-kinetic"
                            };
                            let mut attrs: Vec<Attr<'_>> =
                                vec![Attr::Class(cls), Attr::Href(ext.href)];
                            if ext.active {
                                attrs.push(Attr::Aria("current", "page"));
                            }
                            nav.el("a", &attrs, |a: &mut HtmlBuf| {
                                if let Some(ic) = ext.icon {
                                    icon_sized(ic, IconSize::Md).render_to(a);
                                }
                                a.text(ext.label);
                                if let Some(n) = ext.counter {
                                    a.text(" ");
                                    a.el("span", &[Attr::Class("counter")], n);
                                }
                            });
                        }
                    },
                );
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
                    brand.el(
                        "a",
                        &[Attr::Class("brand-mark"), Attr::Href("/")],
                        |a: &mut HtmlBuf| {
                            icon_sized(Icon::Arks, IconSize::Brand).render_to(a);
                            a.el("strong", &[], "arks");
                        },
                    );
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
                    f.el(
                        "label",
                        &[Attr::For("mr-search-q"), Attr::Class("sr-only")],
                        "Search across repositories",
                    );
                    f.void_el(
                        "input",
                        &[
                            Attr::Id("mr-search-q"),
                            Attr::Type("search"),
                            Attr::Name("q"),
                            Attr::Class("input"),
                            Attr::Placeholder("Search across repos..."),
                        ],
                    );
                    f.el(
                        "button",
                        &[Attr::Class("btn"), Attr::Type("submit")],
                        |btn: &mut HtmlBuf| {
                            icon_sized(Icon::Search, IconSize::Sm).render_to(btn);
                            btn.text("Search");
                        },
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
                                Attr::Aria("label", "Toggle color theme"),
                            ],
                            |btn: &mut HtmlBuf| {
                                icon_sized(Icon::Sun, IconSize::Sm).render_to(btn);
                                btn.text("Theme");
                            },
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
        "dialog",
        &[
            Attr::Id("cmd-modal"),
            Attr::Class("cmd-dialog-native"),
            Attr::Aria("labelledby", "cmd-modal-title"),
        ],
        |dlg: &mut HtmlBuf| {
            dlg.el(
                "div",
                &[Attr::Class("popover-head u-flex u-between u-items-center")],
                |hd: &mut HtmlBuf| {
                    hd.el("span", &[Attr::Id("cmd-modal-title")], "Quick Jump");
                    hd.el(
                        "button",
                        &[
                            Attr::Type("button"),
                            Attr::Class("btn"),
                            Attr::Data("action", "close-cmd"),
                            Attr::Aria("label", "Close command palette"),
                        ],
                        |btn: &mut HtmlBuf| {
                            icon_sized(Icon::X, IconSize::Sm).render_to(btn);
                            btn.text("Close");
                        },
                    );
                },
            );
            dlg.el(
                "div",
                &[Attr::Class("cmd-search-box")],
                |sb: &mut HtmlBuf| {
                    sb.el(
                        "label",
                        &[Attr::For("cmd-input"), Attr::Class("sr-only")],
                        "Filter commands",
                    );
                    sb.void_el(
                        "input",
                        &[
                            Attr::Id("cmd-input"),
                            Attr::Type("search"),
                            Attr::Class("input"),
                            Attr::Placeholder("Filter commands..."),
                        ],
                    );
                },
            );
            dlg.el("div", &[Attr::Class("cmd-list")], |list: &mut HtmlBuf| {
                for (label, href, hint) in &items {
                    list.el(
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

    /// Static HTML accessibility lint helper (WP-A11Y-7):
    /// checks skip link, active `aria-current="page"`, no duplicate `id="..."`,
    /// `<dialog>` accessible name, and no unlabeled non-hidden `<input>`.
    fn assert_static_a11y_baseline(html: &str, expect_nav: bool) {
        assert!(
            html.contains("class=\"skip-link\"") && html.contains("href=\"#main-content\""),
            "missing WCAG 2.4.1 skip link to #main-content"
        );
        assert!(
            html.contains("id=\"main-content\""),
            "missing #main-content landmark target"
        );
        assert!(
            html.contains("aria-live=\"polite\""),
            "missing WCAG 4.1.3 aria-live toast region"
        );
        if expect_nav {
            assert!(
                html.contains("aria-current=\"page\""),
                "missing aria-current=\"page\" on active navigation tab"
            );
        }
        // Check duplicate id="..." attributes.
        let mut ids = std::collections::HashSet::new();
        let mut cursor = html;
        while let Some(pos) = cursor.find(" id=\"") {
            let rest = &cursor[pos + 5..];
            if let Some(end) = rest.find('"') {
                let id = &rest[..end];
                assert!(ids.insert(id.to_string()), "duplicate HTML id=\"{id}\"");
                cursor = &rest[end + 1..];
            } else {
                break;
            }
        }
        // Every <dialog ...> must carry aria-label or aria-labelledby.
        let mut dcur = html;
        while let Some(pos) = dcur.find("<dialog") {
            let rest = &dcur[pos..];
            if let Some(end) = rest.find('>') {
                let tag = &rest[..=end];
                assert!(
                    tag.contains("aria-label=") || tag.contains("aria-labelledby="),
                    "unlabelled <dialog>: {tag}"
                );
                dcur = &rest[end + 1..];
            } else {
                break;
            }
        }
        // Every non-hidden <input ...> must have aria-label or a matching <label for="id">.
        let mut icur = html;
        while let Some(pos) = icur.find("<input") {
            let rest = &icur[pos..];
            if let Some(end) = rest.find('>') {
                let tag = &rest[..=end];
                if !tag.contains("type=\"hidden\"") && !tag.contains("aria-label=") {
                    let has_for = tag
                        .find("id=\"")
                        .and_then(|ip| {
                            let r = &tag[ip + 4..];
                            r.find('"').map(|e| &r[..e])
                        })
                        .is_some_and(|id| html.contains(&format!("for=\"{id}\"")));
                    assert!(has_for, "unlabelled <input>: {tag}");
                }
                icur = &rest[end + 1..];
            } else {
                break;
            }
        }
    }

    #[test]
    fn repo_and_multirepo_shells_pass_static_a11y_and_no_glyph_guards() {
        let req = HttpRequest::new("GET", "/issues", "", Vec::new());
        let ctx = RequestCtx::new(&req, MountPrefix::root());
        let repo_resp = respond_page(
            &ctx,
            Page {
                status: 200,
                title: "Issues — alpha",
                description: "Demo",
                shell: ShellKind::Repo {
                    header: sample_header(),
                    tab: RepoTab::Issues,
                    extra_tabs: &[],
                },
                main: "Main body",
                extra_css: &[],
                extra_js: &[],
            },
        );
        let repo_html = String::from_utf8(repo_resp.body).unwrap();
        assert_static_a11y_baseline(&repo_html, true);
        assert!(repo_html.contains("#i-arks"));
        assert!(repo_html.contains("#i-circle-dot"));
        assert!(!repo_html.contains("HTMX v2"));
        assert!(!repo_html.contains("arks serve"));
        for &glyph in crate::web::ui::icons::FORBIDDEN_GLYPH_ICONS {
            assert!(
                !repo_html.contains(glyph),
                "forbidden glyph icon '{glyph}' found in Repo shell HTML"
            );
        }

        let mr_resp = respond_page(
            &ctx,
            Page {
                status: 200,
                title: "arks",
                description: "Multi-repo",
                shell: ShellKind::MultiRepoRoot {
                    repo_count: Some(3),
                },
                main: "Repos",
                extra_css: &[],
                extra_js: &[],
            },
        );
        let mr_html = String::from_utf8(mr_resp.body).unwrap();
        assert_static_a11y_baseline(&mr_html, false);
        for &glyph in crate::web::ui::icons::FORBIDDEN_GLYPH_ICONS {
            assert!(
                !mr_html.contains(glyph),
                "forbidden glyph icon '{glyph}' found in MultiRepo shell HTML"
            );
        }
    }
}
