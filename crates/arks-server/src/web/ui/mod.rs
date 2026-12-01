//! Strict-CSP UI component primitives and unified document shell shared across
//! single-repo, multi-repo, auth, and `v2.0` Kinetic/Stacks views.

pub mod components;
pub mod icons;
pub mod shell;

pub use components::{
    Alert, Badge, BadgeTone, Card, EmptyState, Form, FormMethod, StatCard, TextInput, Toolbar,
};
pub use icons::{FORBIDDEN_GLYPH_ICONS, Icon, IconEl, IconSize, icon, icon_sized};
pub use shell::{
    NavTab, Page, RepoHeaderView, RepoTab, STRICT_WEB_UI_CSP, ShellKind, respond_html,
    respond_page, respond_partial,
};
