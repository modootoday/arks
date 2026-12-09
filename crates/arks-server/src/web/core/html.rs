//! Escape-by-default single-buffer HTML rendering engine with compile-time strict-CSP
//! attribute guarantees (zero inline `style="..."` or `on*="..."` constructors).

use std::fmt::Write as _;

/// Append `input` to `out` with strict HTML entity escaping (`&`, `<`, `>`, `"`, `'`).
pub fn write_html_escaped(out: &mut String, input: &str) {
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
}

/// Percent-encode a single URL path segment or query value (RFC 3986 unreserved set).
pub fn url_encode_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// Audited compile-time static HTML fragment (e.g. inline SVG icon literals).
///
/// Intentionally accepts only `&'static str` so runtime user input cannot bypass escaping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrustedHtml(&'static str);

impl TrustedHtml {
    /// Construct a trusted static HTML literal.
    pub const fn from_static(html: &'static str) -> Self {
        Self(html)
    }

    pub const fn as_str(self) -> &'static str {
        self.0
    }
}

/// Audited dynamic HTML produced exclusively by internal sanitizing renderers
/// (e.g. syntax highlighter or sanitized Markdown converter).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SanitizedHtml(String);

impl SanitizedHtml {
    /// Wrap pre-sanitized HTML output from an audited internal subsystem.
    pub fn from_audited(html: String) -> Self {
        Self(html)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Typed HTML attributes enforcing strict CSP by omitting `style` and `on*` constructors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Attr<'a> {
    Class(&'a str),
    Id(&'a str),
    Href(&'a str),
    Src(&'a str),
    Action(&'a str),
    Method(&'a str),
    Name(&'a str),
    Value(&'a str),
    Type(&'a str),
    Placeholder(&'a str),
    Title(&'a str),
    Rel(&'a str),
    Role(&'a str),
    Target(&'a str),
    Alt(&'a str),
    Lang(&'a str),
    Content(&'a str),
    Property(&'a str),
    Charset(&'a str),
    Width(&'a str),
    Height(&'a str),
    Rows(&'a str),
    Colspan(&'a str),
    For(&'a str),
    /// `data-<suffix>="<escaped>"`
    Data(&'static str, &'a str),
    /// `aria-<suffix>="<escaped>"`
    Aria(&'static str, &'a str),
    /// `hx-<suffix>="<escaped>"`
    Hx(&'static str, &'a str),
    Required,
    Hidden,
    Disabled,
    Checked,
    Selected,
    Defer,
    Open,
}

impl<'a> Attr<'a> {
    fn write_to(&self, out: &mut String) {
        match *self {
            Attr::Class(v) => write_kv(out, "class", v),
            Attr::Id(v) => write_kv(out, "id", v),
            Attr::Href(v) => write_kv(out, "href", v),
            Attr::Src(v) => write_kv(out, "src", v),
            Attr::Action(v) => write_kv(out, "action", v),
            Attr::Method(v) => write_kv(out, "method", v),
            Attr::Name(v) => write_kv(out, "name", v),
            Attr::Value(v) => write_kv(out, "value", v),
            Attr::Type(v) => write_kv(out, "type", v),
            Attr::Placeholder(v) => write_kv(out, "placeholder", v),
            Attr::Title(v) => write_kv(out, "title", v),
            Attr::Rel(v) => write_kv(out, "rel", v),
            Attr::Role(v) => write_kv(out, "role", v),
            Attr::Target(v) => write_kv(out, "target", v),
            Attr::Alt(v) => write_kv(out, "alt", v),
            Attr::Lang(v) => write_kv(out, "lang", v),
            Attr::Content(v) => write_kv(out, "content", v),
            Attr::Property(v) => write_kv(out, "property", v),
            Attr::Charset(v) => write_kv(out, "charset", v),
            Attr::Width(v) => write_kv(out, "width", v),
            Attr::Height(v) => write_kv(out, "height", v),
            Attr::Rows(v) => write_kv(out, "rows", v),
            Attr::Colspan(v) => write_kv(out, "colspan", v),
            Attr::For(v) => write_kv(out, "for", v),
            Attr::Data(suffix, v) => write_prefixed_kv(out, "data-", suffix, v),
            Attr::Aria(suffix, v) => write_prefixed_kv(out, "aria-", suffix, v),
            Attr::Hx(suffix, v) => write_prefixed_kv(out, "hx-", suffix, v),
            Attr::Required => out.push_str(" required"),
            Attr::Hidden => out.push_str(" hidden"),
            Attr::Disabled => out.push_str(" disabled"),
            Attr::Checked => out.push_str(" checked"),
            Attr::Selected => out.push_str(" selected"),
            Attr::Defer => out.push_str(" defer"),
            Attr::Open => out.push_str(" open"),
        }
    }
}

fn write_kv(out: &mut String, key: &str, val: &str) {
    out.push(' ');
    out.push_str(key);
    out.push_str("=\"");
    write_html_escaped(out, val);
    out.push('"');
}

fn write_prefixed_kv(out: &mut String, prefix: &str, suffix: &str, val: &str) {
    out.push(' ');
    out.push_str(prefix);
    out.push_str(suffix);
    out.push_str("=\"");
    write_html_escaped(out, val);
    out.push('"');
}

/// Single-buffer HTML writer avoiding intermediate `format!()` heap allocations.
#[derive(Debug, Default, Clone)]
pub struct HtmlBuf {
    buf: String,
}

impl HtmlBuf {
    pub fn new() -> Self {
        Self { buf: String::new() }
    }

    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            buf: String::with_capacity(capacity),
        }
    }

    /// Write escaped text content.
    pub fn text(&mut self, input: &str) -> &mut Self {
        write_html_escaped(&mut self.buf, input);
        self
    }

    /// Write a compile-time trusted static HTML literal.
    pub fn raw_trusted(&mut self, html: TrustedHtml) -> &mut Self {
        self.buf.push_str(html.as_str());
        self
    }

    /// Write audited dynamic HTML (e.g. syntax-highlighted lines or sanitized Markdown).
    pub fn raw_sanitized(&mut self, html: &SanitizedHtml) -> &mut Self {
        self.buf.push_str(html.as_str());
        self
    }

    /// Render any [`Render`] value directly into this buffer.
    pub fn push(&mut self, node: impl Render) -> &mut Self {
        node.render_to(self);
        self
    }

    /// Write a normal HTML element `<tag ...attrs>children</tag>`.
    pub fn el(
        &mut self,
        tag: &'static str,
        attrs: &[Attr<'_>],
        children: impl Render,
    ) -> &mut Self {
        self.buf.push('<');
        self.buf.push_str(tag);
        for attr in attrs {
            attr.write_to(&mut self.buf);
        }
        self.buf.push('>');
        children.render_to(self);
        self.buf.push_str("</");
        self.buf.push_str(tag);
        self.buf.push('>');
        self
    }

    /// Write an HTML void element (`<input ...>`, `<meta ...>`, `<link ...>`, `<img ...>`).
    pub fn void_el(&mut self, tag: &'static str, attrs: &[Attr<'_>]) -> &mut Self {
        self.buf.push('<');
        self.buf.push_str(tag);
        for attr in attrs {
            attr.write_to(&mut self.buf);
        }
        self.buf.push('>');
        self
    }

    /// Consume the buffer and return the rendered HTML string.
    pub fn finish(self) -> String {
        self.buf
    }

    pub fn as_str(&self) -> &str {
        &self.buf
    }
}

/// Composable UI rendering trait. Dynamic text implementations ALWAYS escape HTML.
pub trait Render {
    fn render_to(&self, out: &mut HtmlBuf);

    /// Convenience helper to render a standalone fragment to `String`.
    fn render_to_string(&self) -> String {
        let mut buf = HtmlBuf::with_capacity(256);
        self.render_to(&mut buf);
        buf.finish()
    }
}

impl Render for () {
    fn render_to(&self, _out: &mut HtmlBuf) {}
}

impl Render for &str {
    fn render_to(&self, out: &mut HtmlBuf) {
        out.text(self);
    }
}

impl Render for String {
    fn render_to(&self, out: &mut HtmlBuf) {
        out.text(self);
    }
}

impl Render for &String {
    fn render_to(&self, out: &mut HtmlBuf) {
        out.text(self);
    }
}

impl Render for usize {
    fn render_to(&self, out: &mut HtmlBuf) {
        let _ = write!(out.buf, "{self}");
    }
}

impl Render for u64 {
    fn render_to(&self, out: &mut HtmlBuf) {
        let _ = write!(out.buf, "{self}");
    }
}

impl Render for i64 {
    fn render_to(&self, out: &mut HtmlBuf) {
        let _ = write!(out.buf, "{self}");
    }
}

impl Render for TrustedHtml {
    fn render_to(&self, out: &mut HtmlBuf) {
        out.raw_trusted(*self);
    }
}

impl Render for SanitizedHtml {
    fn render_to(&self, out: &mut HtmlBuf) {
        out.raw_sanitized(self);
    }
}

impl Render for &SanitizedHtml {
    fn render_to(&self, out: &mut HtmlBuf) {
        out.raw_sanitized(self);
    }
}

impl<T: Render> Render for Option<T> {
    fn render_to(&self, out: &mut HtmlBuf) {
        if let Some(inner) = self {
            inner.render_to(out);
        }
    }
}

impl<T: Render> Render for &[T] {
    fn render_to(&self, out: &mut HtmlBuf) {
        for item in *self {
            item.render_to(out);
        }
    }
}

impl<T: Render> Render for Vec<T> {
    fn render_to(&self, out: &mut HtmlBuf) {
        for item in self {
            item.render_to(out);
        }
    }
}

impl<A: Render, B: Render> Render for (A, B) {
    fn render_to(&self, out: &mut HtmlBuf) {
        self.0.render_to(out);
        self.1.render_to(out);
    }
}

impl<A: Render, B: Render, C: Render> Render for (A, B, C) {
    fn render_to(&self, out: &mut HtmlBuf) {
        self.0.render_to(out);
        self.1.render_to(out);
        self.2.render_to(out);
    }
}

impl<F: Fn(&mut HtmlBuf)> Render for F {
    fn render_to(&self, out: &mut HtmlBuf) {
        self(out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dynamic_strings_and_attrs_escape_by_default() {
        let xss = "<script>alert(\"x\" & 'y')</script>";
        let mut buf = HtmlBuf::new();
        buf.el("a", &[Attr::Href(xss), Attr::Title(xss)], xss);
        let html = buf.finish();
        assert!(!html.contains("<script>"));
        assert!(
            html.contains("&lt;script&gt;alert(&quot;x&quot; &amp; &#x27;y&#x27;)&lt;/script&gt;")
        );
    }

    #[test]
    fn trusted_and_sanitized_html_render_verbatim() {
        let icon = TrustedHtml::from_static("<svg viewBox=\"0 0 16 16\"></svg>");
        let md = SanitizedHtml::from_audited("<p>safe</p>".into());
        let mut buf = HtmlBuf::new();
        buf.el("div", &[Attr::Class("box")], (icon, &md));
        assert_eq!(
            buf.finish(),
            "<div class=\"box\"><svg viewBox=\"0 0 16 16\"></svg><p>safe</p></div>"
        );
    }

    #[test]
    fn url_encode_component_handles_special_chars() {
        assert_eq!(
            url_encode_component("feat/a b#1?x=2"),
            "feat%2Fa%20b%231%3Fx%3D2"
        );
        assert_eq!(url_encode_component("safe_name-1.0~rc"), "safe_name-1.0~rc");
    }

    #[test]
    fn strict_csp_zero_inline_styles_and_handlers_in_renderers() {
        use std::path::{Path, PathBuf};

        fn collect_rs(dir: &Path, out: &mut Vec<PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    collect_rs(&p, out);
                } else if p.extension().and_then(|e| e.to_str()) == Some("rs") {
                    out.push(p);
                }
            }
        }

        let src_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        collect_rs(&src_dir.join("web_ui"), &mut files);
        collect_rs(&src_dir.join("web"), &mut files);
        let multi_repo = src_dir.join("multi_repo.rs");
        if multi_repo.exists() {
            files.push(multi_repo);
        }
        files.sort();
        assert!(!files.is_empty(), "expected web_ui/web renderer files");

        let forbidden = [
            "style=\\\"",
            "style='",
            "onclick=\\\"",
            "onclick='",
            "onsubmit=\\\"",
            "onsubmit='",
            "onchange=\\\"",
            "onchange='",
            "oninput=\\\"",
            "oninput='",
        ];

        let mut violations = Vec::new();
        for path in &files {
            let content = std::fs::read_to_string(path).expect("read renderer file");
            let mut in_cfg_test = false;
            for (idx, line) in content.lines().enumerate() {
                let trimmed = line.trim();
                if trimmed == "#[cfg(test)]" {
                    in_cfg_test = true;
                }
                if in_cfg_test || trimmed.starts_with("//") {
                    continue;
                }
                for pat in forbidden {
                    if line.contains(pat) {
                        violations.push(format!(
                            "{}:{}: forbidden Strict-CSP pattern `{pat}` in `{trimmed}`",
                            path.display(),
                            idx + 1
                        ));
                    }
                }
            }
        }

        assert!(
            violations.is_empty(),
            "Strict-CSP regression detected:\n{}",
            violations.join("\n")
        );
    }

    #[test]
    fn zero_legacy_post_render_html_rewriters_in_server() {
        use std::path::{Path, PathBuf};

        fn collect_rs(dir: &Path, out: &mut Vec<PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    collect_rs(&p, out);
                } else if p.extension().and_then(|e| e.to_str()) == Some("rs") {
                    out.push(p);
                }
            }
        }

        let src_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        collect_rs(&src_dir.join("web_ui"), &mut files);
        collect_rs(&src_dir.join("web"), &mut files);
        files.sort();

        let forbidden = [
            "fn decorate_html_for_session",
            "fn inject_csrf_into_post_forms",
            "fn rewrite_response_for_repo_prefix",
            "fn rewrite_repo_prefix_html",
            "fn rewrite_repo_prefix_location",
        ];

        let mut violations = Vec::new();
        for path in &files {
            if path.ends_with("html.rs") {
                continue;
            }
            let content = std::fs::read_to_string(path).expect("read web source");
            for (idx, line) in content.lines().enumerate() {
                for pat in forbidden {
                    if line.contains(pat) {
                        violations.push(format!(
                            "{}:{}: legacy post-processor `{pat}` must not be reintroduced",
                            path.display(),
                            idx + 1
                        ));
                    }
                }
            }
        }
        assert!(
            violations.is_empty(),
            "Legacy post-render HTML rewriter regression:\n{}",
            violations.join("\n")
        );
    }
}
