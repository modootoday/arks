//! Local loopback HTTP/SVG/JSON graph viewer for `arks gitk --web`.
//! Implemented by Layer 3 Worker B.

use super::GitkOpts;
use super::model::{CommitDetail, CommitRow, GitkModel, RefBadge, RefKind};
use crate::error::CliResult;
use arks_config::ConfigSet;
use serde_json::{Value, json};
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant};

const DEFAULT_PORT: u16 = 8787;
const MAX_HEADER_BYTES: usize = 16 * 1024;
const SOCKET_TIMEOUT: Duration = Duration::from_secs(2);
const ACCEPT_POLL_SLEEP: Duration = Duration::from_millis(15);

const CSP_HEADER: &str = "default-src 'none'; style-src 'self' 'unsafe-inline'; script-src 'self'; img-src 'self'; connect-src 'self'; frame-ancestors 'none'";

const PALETTE: [&str; 6] = [
    "#2563eb", "#16a34a", "#d97706", "#dc2626", "#9333ea", "#0891b2",
];

/// Start the loopback HTTP viewer for `model` on `127.0.0.1`.
pub fn run(model: &mut GitkModel, opts: &GitkOpts) -> CliResult<()> {
    let listener = bind_loopback(opts.port)?;
    let actual_port = listener.local_addr()?.port();
    let url = format!("http://127.0.0.1:{actual_port}/");

    println!("Listening on {url}");
    std::io::stdout().flush()?;

    if !opts.no_browser {
        let cfg = ConfigSet::load(Some(model.repo.common_dir()));
        let _ = crate::cmd::bridge::web_browse::browse(&cfg, None, None, &[url]);
    }

    let max_requests = std::env::var("ARKS_GITK_WEB_MAX_REQUESTS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok());
    if max_requests == Some(0) {
        return Ok(());
    }

    listener.set_nonblocking(true)?;
    let mut handled = 0usize;

    loop {
        if let Some(limit) = max_requests
            && handled >= limit
        {
            break;
        }
        match listener.accept() {
            Ok((mut stream, _addr)) => {
                serve_connection(model, &mut stream);
                handled += 1;
            }
            Err(ref e) if e.kind() == ErrorKind::WouldBlock => {
                std::thread::sleep(ACCEPT_POLL_SLEEP);
            }
            Err(ref e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        }
    }

    Ok(())
}

fn bind_loopback(port: Option<u16>) -> std::io::Result<TcpListener> {
    match port {
        Some(p) => TcpListener::bind(("127.0.0.1", p)),
        None => TcpListener::bind(("127.0.0.1", DEFAULT_PORT))
            .or_else(|_| TcpListener::bind(("127.0.0.1", 0))),
    }
}

fn serve_connection(model: &GitkModel, stream: &mut TcpStream) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(SOCKET_TIMEOUT));
    let _ = stream.set_write_timeout(Some(SOCKET_TIMEOUT));

    let raw = match read_request_head(stream) {
        Ok(Some(bytes)) => bytes,
        Ok(None) | Err(_) => return,
    };

    let (method, response) = match parse_http_request(&raw) {
        Ok((method, target)) => {
            if method != "GET" && method != "HEAD" {
                (method, method_not_allowed())
            } else {
                (method, route_request(model, &target))
            }
        }
        Err(RequestError::Forbidden) => ("GET", forbidden()),
        Err(RequestError::BadRequest) => ("GET", bad_request()),
    };

    let _ = write_response(stream, &response, method == "HEAD");
}

fn read_request_head(stream: &mut TcpStream) -> std::io::Result<Option<Vec<u8>>> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    let deadline = Instant::now() + SOCKET_TIMEOUT;
    loop {
        let now = Instant::now();
        if now >= deadline {
            return Err(std::io::Error::new(
                ErrorKind::TimedOut,
                "request header timeout",
            ));
        }
        let _ = stream.set_read_timeout(Some(deadline.saturating_duration_since(now)));
        match stream.read(&mut chunk) {
            Ok(0) => {
                if buf.is_empty() {
                    return Ok(None);
                }
                return Ok(Some(buf));
            }
            Ok(n) => {
                if buf.len() + n > MAX_HEADER_BYTES {
                    return Ok(Some(Vec::new()));
                }
                buf.extend_from_slice(&chunk[..n]);
                if find_header_end(&buf).is_some() {
                    return Ok(Some(buf));
                }
            }
            Err(ref e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4)
        .position(|w| w == b"\r\n\r\n")
        .or_else(|| buf.windows(2).position(|w| w == b"\n\n"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RequestError {
    BadRequest,
    Forbidden,
}

fn is_loopback_host(raw: &str) -> bool {
    let host = raw.trim();
    if host.is_empty() {
        return false;
    }
    if let Some(rest) = host.strip_prefix("[::1]") {
        if rest.is_empty() {
            return true;
        }
        return rest
            .strip_prefix(':')
            .is_some_and(|p| !p.is_empty() && p.parse::<u16>().is_ok());
    }
    let (name, port) = match host.rsplit_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (host, None),
    };
    if let Some(p) = port
        && (p.is_empty() || p.parse::<u16>().is_err())
    {
        return false;
    }
    name.eq_ignore_ascii_case("localhost") || name == "127.0.0.1"
}

fn is_loopback_origin(raw: &str) -> bool {
    let origin = raw.trim();
    if origin.is_empty() {
        return true;
    }
    let Some((scheme, rest)) = origin.split_once("://") else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("http") || rest.contains('/') {
        return false;
    }
    is_loopback_host(rest)
}

fn parse_http_request(raw: &[u8]) -> Result<(&str, String), RequestError> {
    if raw.is_empty() {
        return Err(RequestError::BadRequest);
    }
    let text = std::str::from_utf8(raw).map_err(|_| RequestError::BadRequest)?;
    let mut lines = text.lines();
    let first_line = lines
        .next()
        .ok_or(RequestError::BadRequest)?
        .trim_end_matches('\r');
    let mut parts = first_line.split_whitespace();
    let method = parts.next().ok_or(RequestError::BadRequest)?;
    let target = parts.next().ok_or(RequestError::BadRequest)?;
    let version = parts.next().ok_or(RequestError::BadRequest)?;
    if parts.next().is_some()
        || (version != "HTTP/1.1" && version != "HTTP/1.0")
        || !target.starts_with('/')
    {
        return Err(RequestError::BadRequest);
    }

    let mut host: Option<&str> = None;
    let mut origin: Option<&str> = None;
    let mut fetch_site: Option<&str> = None;
    for raw_line in lines {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            break;
        }
        let Some((name, val)) = line.split_once(':') else {
            return Err(RequestError::BadRequest);
        };
        let key = name.trim();
        let val = val.trim();
        if key.eq_ignore_ascii_case("host") {
            if host.is_some() {
                return Err(RequestError::BadRequest);
            }
            host = Some(val);
        } else if key.eq_ignore_ascii_case("origin") {
            origin = Some(val);
        } else if key.eq_ignore_ascii_case("sec-fetch-site") {
            fetch_site = Some(val);
        }
    }

    match host {
        Some(h) if !is_loopback_host(h) => return Err(RequestError::Forbidden),
        None if version == "HTTP/1.1" => return Err(RequestError::BadRequest),
        _ => {}
    }
    if let Some(o) = origin
        && !is_loopback_origin(o)
    {
        return Err(RequestError::Forbidden);
    }
    if let Some(site) = fetch_site
        && site.eq_ignore_ascii_case("cross-site")
    {
        return Err(RequestError::Forbidden);
    }

    let clean_target = target.split('#').next().unwrap_or(target);
    Ok((method, clean_target.to_string()))
}

#[derive(Debug, Clone)]
pub(crate) struct HttpResponse {
    pub(crate) status: u16,
    pub(crate) reason: &'static str,
    pub(crate) content_type: &'static str,
    pub(crate) body: Vec<u8>,
    pub(crate) allow: Option<&'static str>,
}

impl HttpResponse {
    fn ok(content_type: &'static str, body: Vec<u8>) -> Self {
        Self {
            status: 200,
            reason: "OK",
            content_type,
            body,
            allow: None,
        }
    }

    fn err(status: u16, reason: &'static str, content_type: &'static str, body: Vec<u8>) -> Self {
        Self {
            status,
            reason,
            content_type,
            body,
            allow: None,
        }
    }
}

fn bad_request() -> HttpResponse {
    HttpResponse::err(
        400,
        "Bad Request",
        "text/plain; charset=utf-8",
        b"400 Bad Request\n".to_vec(),
    )
}

fn forbidden() -> HttpResponse {
    HttpResponse::err(
        403,
        "Forbidden",
        "text/plain; charset=utf-8",
        b"403 Forbidden\n".to_vec(),
    )
}

fn method_not_allowed() -> HttpResponse {
    let mut resp = HttpResponse::err(
        405,
        "Method Not Allowed",
        "text/plain; charset=utf-8",
        b"405 Method Not Allowed\n".to_vec(),
    );
    resp.allow = Some("GET, HEAD");
    resp
}

fn not_found(json_api: bool) -> HttpResponse {
    if json_api {
        HttpResponse::err(
            404,
            "Not Found",
            "application/json; charset=utf-8",
            b"{\"error\":\"not found\"}\n".to_vec(),
        )
    } else {
        HttpResponse::err(
            404,
            "Not Found",
            "text/plain; charset=utf-8",
            b"404 Not Found\n".to_vec(),
        )
    }
}

fn write_response(
    stream: &mut TcpStream,
    resp: &HttpResponse,
    head_only: bool,
) -> std::io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {} {}\r\n\
         Content-Type: {}\r\n\
         Content-Length: {}\r\n\
         Content-Security-Policy: {CSP_HEADER}\r\n\
         X-Content-Type-Options: nosniff\r\n\
         X-Frame-Options: DENY\r\n\
         Referrer-Policy: no-referrer\r\n\
         Cross-Origin-Resource-Policy: same-origin\r\n\
         Cache-Control: no-store\r\n\
         Connection: close\r\n",
        resp.status,
        resp.reason,
        resp.content_type,
        resp.body.len(),
    );
    if let Some(allow) = resp.allow {
        head.push_str(&format!("Allow: {allow}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    if !head_only {
        stream.write_all(&resp.body)?;
    }
    stream.flush()
}

/// Route an HTTP target (`path` + optional `?query`) to an `HttpResponse`.
pub(crate) fn route_request(model: &GitkModel, target: &str) -> HttpResponse {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    match path {
        "/" => HttpResponse::ok("text/html; charset=utf-8", render_index(model).into_bytes()),
        "/app.css" => HttpResponse::ok("text/css; charset=utf-8", APP_CSS.as_bytes().to_vec()),
        "/app.js" => HttpResponse::ok(
            "application/javascript; charset=utf-8",
            APP_JS.as_bytes().to_vec(),
        ),
        "/graph.svg" => HttpResponse::ok(
            "image/svg+xml; charset=utf-8",
            render_svg(model).into_bytes(),
        ),
        "/api/commits" => {
            let body = render_commits_json(model, query);
            HttpResponse::ok("application/json; charset=utf-8", body.into_bytes())
        }
        _ if path.starts_with("/api/commit/") => {
            let oid_part = &path["/api/commit/".len()..];
            render_commit_detail_response(model, &percent_decode(oid_part))
        }
        _ => not_found(path.starts_with("/api/")),
    }
}

/// Escape text for HTML/SVG element content and attribute values.
/// Mirrors `crate::cmd::bridge::instaweb::gitweb::html::esc` (private module).
fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c if c.is_control() && c != '\n' && c != '\t' => {
                out.push_str(&format!("\\x{:02x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => {
                let hex = |c: u8| (c as char).to_digit(16);
                match (hex(b[i + 1]), hex(b[i + 2])) {
                    (Some(h), Some(l)) => {
                        out.push((h * 16 + l) as u8);
                        i += 2;
                    }
                    _ => out.push(b'%'),
                }
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn ref_kind_str(kind: RefKind) -> &'static str {
    match kind {
        RefKind::Head => "head",
        RefKind::Branch => "branch",
        RefKind::Tag => "tag",
        RefKind::Remote => "remote",
    }
}

fn ref_badge_json(badge: &RefBadge) -> Value {
    json!({
        "kind": ref_kind_str(badge.kind),
        "label": badge.label,
    })
}

/// Render a standalone valid SVG representing the commit DAG.
pub fn render_svg(model: &GitkModel) -> String {
    const ROW_H: usize = 26;
    const LANE_W: usize = 18;
    const PAD_X: usize = 16;
    const PAD_Y: usize = 16;

    let max_lanes = model
        .commits
        .iter()
        .map(|c| c.max_lanes)
        .max()
        .unwrap_or(1)
        .max(1);
    let graph_w = PAD_X * 2 + max_lanes * LANE_W;
    let svg_w = graph_w + 880;
    let svg_h = model.commits.len().max(1) * ROW_H + PAD_Y * 2;

    let mut svg = format!(
        "<svg id=\"dag-svg\" xmlns=\"http://www.w3.org/2000/svg\" width=\"{svg_w}\" height=\"{svg_h}\" viewBox=\"0 0 {svg_w} {svg_h}\" role=\"img\" aria-label=\"Commit DAG\">\n"
    );

    if model.commits.is_empty() {
        svg.push_str(
            "<text x=\"16\" y=\"24\" font-family=\"sans-serif\" font-size=\"13\" fill=\"#64748b\">No commits</text>\n</svg>\n",
        );
        return svg;
    }

    for (row_idx, c) in model.commits.iter().enumerate() {
        let x1 = PAD_X + c.lane * LANE_W;
        let y1 = PAD_Y + row_idx * ROW_H;
        for edge in &c.edges {
            let x2 = PAD_X + edge.to_col * LANE_W;
            let y2 = PAD_Y + edge.to_row * ROW_H;
            let stroke = PALETTE[edge.color % PALETTE.len()];
            let d = if x1 == x2 {
                format!("M {x1} {y1} L {x2} {y2}")
            } else {
                let mid_y = (y1 + y2) / 2;
                format!("M {x1} {y1} C {x1} {mid_y}, {x2} {mid_y}, {x2} {y2}")
            };
            svg.push_str(&format!(
                "<path d=\"{d}\" fill=\"none\" stroke=\"{stroke}\" stroke-width=\"2\"/>\n"
            ));
        }
    }

    let text_x = graph_w + 8;
    for (row_idx, c) in model.commits.iter().enumerate() {
        let cx = PAD_X + c.lane * LANE_W;
        let cy = PAD_Y + row_idx * ROW_H;
        let fill = PALETTE[c.color % PALETTE.len()];
        let oid_hex = c.oid.to_hex();
        svg.push_str(&format!(
            "<g class=\"dag-row\" data-oid=\"{}\"><circle cx=\"{cx}\" cy=\"{cy}\" r=\"4.5\" fill=\"{fill}\" stroke=\"#ffffff\" stroke-width=\"1.5\"/>",
            esc(&oid_hex)
        ));
        svg.push_str(&format!(
            "<text x=\"{text_x}\" y=\"{}\" font-family=\"ui-monospace, SFMono-Regular, Menlo, monospace\" font-size=\"12\" fill=\"#0f172a\">",
            cy + 4
        ));
        svg.push_str(&format!(
            "<tspan class=\"dag-oid\" fill=\"#475569\">{}</tspan>",
            esc(&c.short_oid)
        ));
        for badge in &c.refs {
            svg.push_str(&format!(
                "<tspan class=\"dag-ref ref-{}\" fill=\"#1d4ed8\"> [{}]</tspan>",
                ref_kind_str(badge.kind),
                esc(&badge.label)
            ));
        }
        svg.push_str(&format!(
            "<tspan class=\"dag-subj\" font-family=\"sans-serif\"> {}</tspan>",
            esc(&c.subject)
        ));
        svg.push_str("</text></g>\n");
    }

    svg.push_str("</svg>\n");
    svg
}

fn render_index(model: &GitkModel) -> String {
    let initial_oid = model
        .commits
        .get(model.initial_selected)
        .map(|c| c.oid.to_hex())
        .unwrap_or_default();

    let mut ref_options = String::from("<option value=\"\">All refs</option>");
    for badge in &model.all_refs {
        let label = esc(&badge.label);
        ref_options.push_str(&format!("<option value=\"{label}\">{label}</option>"));
    }

    let mut rows_html = String::new();
    for (idx, c) in model.commits.iter().enumerate() {
        let oid = c.oid.to_hex();
        let sel_cls = if idx == model.initial_selected {
            " class=\"commit-row selected\""
        } else {
            " class=\"commit-row\""
        };
        let mut refs_html = String::new();
        for r in &c.refs {
            refs_html.push_str(&format!(
                "<span class=\"ref-badge ref-{}\">{}</span>",
                ref_kind_str(r.kind),
                esc(&r.label)
            ));
        }
        rows_html.push_str(&format!(
            "<tr{sel_cls} data-oid=\"{}\"><td class=\"col-graph\">{}</td><td class=\"col-oid\">{}</td><td class=\"col-subj\">{}{}</td><td class=\"col-author\">{}</td><td class=\"col-date\">{}</td></tr>\n",
            esc(&oid),
            esc(&c.graph_prefix),
            esc(&c.short_oid),
            refs_html,
            esc(&c.subject),
            esc(&c.author_name),
            esc(&c.author_date),
        ));
    }

    let count = model.commits.len();
    let count_label = if count == 1 {
        "1 commit".to_string()
    } else {
        format!("{count} commits")
    };
    let svg = render_svg(model);

    format!(
        "<!DOCTYPE html>\n\
         <html lang=\"en\">\n\
         <head>\n\
         <meta charset=\"utf-8\"/>\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"/>\n\
         <title>arks gitk</title>\n\
         <link rel=\"stylesheet\" href=\"/app.css\"/>\n\
         </head>\n\
         <body data-initial-selected=\"{}\">\n\
         <header id=\"toolbar\">\n\
           <span class=\"brand\">arks gitk</span>\n\
           <select id=\"ref-filter\" aria-label=\"Filter by ref\">{ref_options}</select>\n\
           <input id=\"search-box\" type=\"search\" placeholder=\"Search OID, author, message, ref...\"/>\n\
           <span id=\"commit-count\" class=\"badge\">{count_label}</span>\n\
         </header>\n\
         <main id=\"workspace\">\n\
           <section id=\"top-pane\">\n\
             <div id=\"dag-wrap\">{svg}</div>\n\
             <div id=\"table-wrap\">\n\
               <table id=\"commit-table\">\n\
                 <thead><tr><th>Graph</th><th>Commit</th><th>Subject</th><th>Author</th><th>Date</th></tr></thead>\n\
                 <tbody id=\"commit-tbody\">{rows_html}</tbody>\n\
               </table>\n\
             </div>\n\
           </section>\n\
           <section id=\"bottom-pane\">\n\
             <div id=\"detail-pane\">\n\
               <div id=\"commit-meta\" class=\"meta\">Select a commit to inspect details and diff.</div>\n\
               <div id=\"diff-view\" class=\"diff\"></div>\n\
             </div>\n\
             <aside id=\"files-pane\">\n\
               <div class=\"pane-title\">Changed Files</div>\n\
               <ul id=\"file-list\"></ul>\n\
             </aside>\n\
           </section>\n\
         </main>\n\
         <script src=\"/app.js\" defer></script>\n\
         </body>\n\
         </html>\n",
        esc(&initial_oid),
    )
}

fn parse_query_params(query: &str) -> (Option<String>, Option<String>, Option<usize>) {
    let mut q = None;
    let mut ref_name = None;
    let mut limit = None;
    for pair in query.split('&').filter(|s| !s.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let val = percent_decode(v);
        match k {
            "q" if !val.trim().is_empty() => q = Some(val.trim().to_ascii_lowercase()),
            "ref" if !val.trim().is_empty() => ref_name = Some(val.trim().to_string()),
            "limit" => limit = val.trim().parse::<usize>().ok(),
            _ => {}
        }
    }
    (q, ref_name, limit)
}

fn commit_matches_ref(c: &CommitRow, target: &str) -> bool {
    c.refs.iter().any(|r| {
        r.label == target
            || (r.kind == RefKind::Head && r.label.strip_prefix("HEAD -> ") == Some(target))
    })
}

fn commit_matches_query(c: &CommitRow, q_lower: &str) -> bool {
    c.oid.to_hex().to_ascii_lowercase().contains(q_lower)
        || c.short_oid.to_ascii_lowercase().contains(q_lower)
        || c.subject.to_ascii_lowercase().contains(q_lower)
        || c.message.to_ascii_lowercase().contains(q_lower)
        || c.author_name.to_ascii_lowercase().contains(q_lower)
        || c.author_email.to_ascii_lowercase().contains(q_lower)
        || c.refs
            .iter()
            .any(|r| r.label.to_ascii_lowercase().contains(q_lower))
}

fn render_commits_json(model: &GitkModel, query: &str) -> String {
    let (q, ref_filter, limit) = parse_query_params(query);
    let mut commits_json = Vec::new();

    if limit != Some(0) {
        for c in &model.commits {
            if let Some(ref target) = ref_filter
                && !commit_matches_ref(c, target)
            {
                continue;
            }
            if let Some(ref q_lower) = q
                && !commit_matches_query(c, q_lower)
            {
                continue;
            }
            let edges: Vec<Value> = c
                .edges
                .iter()
                .map(|e| {
                    json!({
                        "from_col": e.from_col,
                        "to_col": e.to_col,
                        "to_row": e.to_row,
                        "color": e.color,
                    })
                })
                .collect();
            let refs: Vec<Value> = c.refs.iter().map(ref_badge_json).collect();
            let parents: Vec<String> = c.parents.iter().map(|p| p.to_hex()).collect();
            commits_json.push(json!({
                "oid": c.oid.to_hex(),
                "short_oid": c.short_oid,
                "parents": parents,
                "subject": c.subject,
                "author": format!("{} <{}>", c.author_name, c.author_email),
                "author_name": c.author_name,
                "author_date": c.author_date,
                "graph_prefix": c.graph_prefix,
                "lane": c.lane,
                "color": c.color,
                "max_lanes": c.max_lanes,
                "edges": edges,
                "refs": refs,
            }));
            if let Some(max) = limit
                && commits_json.len() >= max
            {
                break;
            }
        }
    }

    let all_refs: Vec<Value> = model.all_refs.iter().map(ref_badge_json).collect();
    json!({
        "commits": commits_json,
        "refs": all_refs,
        "total": model.commits.len(),
    })
    .to_string()
}

fn find_commit_index(model: &GitkModel, oid_query: &str) -> Option<usize> {
    let needle = oid_query.trim().to_ascii_lowercase();
    if needle.len() < 4 || !needle.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    if let Some(exact) = model.commits.iter().position(|c| c.oid.to_hex() == needle) {
        return Some(exact);
    }
    let mut matched = None;
    for (idx, c) in model.commits.iter().enumerate() {
        if c.oid.to_hex().starts_with(&needle) {
            if matched.is_some() {
                return None;
            }
            matched = Some(idx);
        }
    }
    matched
}

fn commit_detail_json(detail: &CommitDetail) -> Value {
    let refs: Vec<Value> = detail.refs.iter().map(ref_badge_json).collect();
    let files: Vec<Value> = detail
        .files
        .iter()
        .map(|f| {
            json!({
                "status": f.status.to_string(),
                "path": f.path,
                "insertions": f.insertions,
                "deletions": f.deletions,
            })
        })
        .collect();
    let offsets: Vec<Value> = detail
        .file_offsets
        .iter()
        .map(|(path, offset)| {
            json!({
                "path": path,
                "offset": offset,
            })
        })
        .collect();

    json!({
        "oid": detail.oid,
        "short_oid": detail.short_oid,
        "parents": detail.parents,
        "refs": refs,
        "author": detail.author,
        "author_date": detail.author_date,
        "committer": detail.committer,
        "committer_date": detail.committer_date,
        "message": detail.message,
        "files": files,
        "diff_lines": detail.diff_lines,
        "file_offsets": offsets,
    })
}

fn render_commit_detail_response(model: &GitkModel, oid_part: &str) -> HttpResponse {
    let Some(idx) = find_commit_index(model, oid_part) else {
        return not_found(true);
    };
    match model.commit_detail(idx) {
        Ok(detail) => HttpResponse::ok(
            "application/json; charset=utf-8",
            commit_detail_json(&detail).to_string().into_bytes(),
        ),
        Err(e) => HttpResponse::err(
            500,
            "Internal Server Error",
            "application/json; charset=utf-8",
            json!({ "error": e.to_string() }).to_string().into_bytes(),
        ),
    }
}

const APP_CSS: &str = r##"*, *::before, *::after { box-sizing: border-box; }
html, body {
  margin: 0;
  padding: 0;
  height: 100%;
  font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif;
  color: #0f172a;
  background: #f8fafc;
}
body { display: flex; flex-direction: column; overflow: hidden; }
#toolbar {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 8px 14px;
  background: #0f172a;
  color: #f8fafc;
  border-bottom: 1px solid #334155;
  flex: 0 0 auto;
}
.brand { font-weight: 700; font-size: 14px; letter-spacing: 0.02em; }
#ref-filter, #search-box {
  background: #1e293b;
  color: #f8fafc;
  border: 1px solid #475569;
  border-radius: 4px;
  padding: 4px 8px;
  font-size: 13px;
}
#search-box { flex: 1 1 240px; max-width: 420px; }
.badge {
  margin-left: auto;
  font-size: 12px;
  background: #1e293b;
  border: 1px solid #475569;
  border-radius: 999px;
  padding: 2px 10px;
}
#workspace {
  flex: 1 1 auto;
  display: flex;
  flex-direction: column;
  min-height: 0;
}
#top-pane {
  flex: 0 0 44%;
  min-height: 160px;
  display: grid;
  grid-template-columns: minmax(260px, 42%) 1fr;
  border-bottom: 2px solid #cbd5e1;
  background: #ffffff;
  overflow: hidden;
}
#dag-wrap, #table-wrap { overflow: auto; height: 100%; }
#dag-wrap { border-right: 1px solid #e2e8f0; background: #fcfcfd; }
.dag-row { cursor: pointer; }
.dag-row:hover circle { r: 6; }
#commit-table {
  width: 100%;
  border-collapse: collapse;
  font-size: 12.5px;
}
#commit-table th {
  position: sticky;
  top: 0;
  background: #f1f5f9;
  text-align: left;
  padding: 5px 8px;
  border-bottom: 1px solid #cbd5e1;
  font-weight: 600;
}
#commit-table td {
  padding: 4px 8px;
  border-bottom: 1px solid #f1f5f9;
  white-space: nowrap;
}
.commit-row { cursor: pointer; }
.commit-row:hover { background: #f1f5f9; }
.commit-row.selected { background: #dbeafe; }
.col-graph, .col-oid { font-family: ui-monospace, SFMono-Regular, Menlo, monospace; }
.col-oid { color: #475569; }
.col-subj { max-width: 520px; overflow: hidden; text-overflow: ellipsis; }
.ref-badge {
  display: inline-block;
  padding: 1px 6px;
  margin-right: 5px;
  border-radius: 3px;
  font-size: 11px;
  font-weight: 600;
  border: 1px solid transparent;
}
.ref-head { background: #dcfce7; color: #166534; border-color: #86efac; }
.ref-branch { background: #dbeafe; color: #1e40af; border-color: #93c5fd; }
.ref-tag { background: #fef3c7; color: #92400e; border-color: #fcd34d; }
.ref-remote { background: #f3e8ff; color: #6b21a8; border-color: #d8b4fe; }
#bottom-pane {
  flex: 1 1 56%;
  min-height: 160px;
  display: grid;
  grid-template-columns: 1fr minmax(220px, 28%);
  overflow: hidden;
}
#detail-pane {
  display: flex;
  flex-direction: column;
  overflow: hidden;
  border-right: 1px solid #cbd5e1;
  background: #ffffff;
}
.meta {
  padding: 10px 14px;
  background: #f8fafc;
  border-bottom: 1px solid #e2e8f0;
  font-size: 12.5px;
  line-height: 1.45;
  flex: 0 0 auto;
}
.meta pre {
  margin: 6px 0 0;
  white-space: pre-wrap;
  font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
  font-size: 12.5px;
}
#diff-view {
  flex: 1 1 auto;
  overflow: auto;
  padding: 8px 0;
  font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
  font-size: 12px;
  line-height: 1.45;
}
.diff-line { padding: 0 12px; white-space: pre; }
.diff-add { background: #dcfce7; color: #14532d; }
.diff-del { background: #fee2e2; color: #7f1d1d; }
.diff-hunk { background: #eff6ff; color: #1d4ed8; font-weight: 600; }
.diff-head { background: #f1f5f9; color: #0f172a; font-weight: 700; border-top: 1px solid #cbd5e1; margin-top: 4px; }
#files-pane {
  display: flex;
  flex-direction: column;
  overflow: hidden;
  background: #fcfcfd;
}
.pane-title {
  padding: 7px 10px;
  font-size: 12.5px;
  font-weight: 700;
  background: #f1f5f9;
  border-bottom: 1px solid #cbd5e1;
}
#file-list {
  list-style: none;
  margin: 0;
  padding: 0;
  overflow: auto;
  flex: 1 1 auto;
  font-size: 12.5px;
}
.file-item {
  display: flex;
  justify-content: space-between;
  gap: 8px;
  padding: 6px 10px;
  border-bottom: 1px solid #f1f5f9;
  cursor: pointer;
}
.file-item:hover { background: #f1f5f9; }
.file-item.active { background: #dbeafe; font-weight: 600; }
.file-stat { font-family: ui-monospace, SFMono-Regular, Menlo, monospace; color: #475569; }
@media (max-width: 860px) {
  #top-pane, #bottom-pane { grid-template-columns: 1fr; }
}
"##;

const APP_JS: &str = r##"(() => {
  const SVG_NS = "http://www.w3.org/2000/svg";
  const PALETTE = ["#2563eb", "#16a34a", "#d97706", "#dc2626", "#9333ea", "#0891b2"];

  const refSelect = document.getElementById("ref-filter");
  const searchBox = document.getElementById("search-box");
  const countBadge = document.getElementById("commit-count");
  const dagWrap = document.getElementById("dag-wrap");
  const tbody = document.getElementById("commit-tbody");
  const metaEl = document.getElementById("commit-meta");
  const diffEl = document.getElementById("diff-view");
  const fileListEl = document.getElementById("file-list");

  let commits = Array.from(tbody.querySelectorAll("tr.commit-row")).map((tr) => ({
    oid: tr.dataset.oid || "",
  }));
  let selectedOid = document.body.dataset.initialSelected || (commits[0] && commits[0].oid) || "";
  let fileOffsets = new Map();
  let debounceTimer = null;

  function highlightSelection() {
    for (const tr of tbody.querySelectorAll("tr.commit-row")) {
      const active = tr.dataset.oid === selectedOid;
      tr.classList.toggle("selected", active);
      if (active) {
        tr.scrollIntoView({ block: "nearest" });
      }
    }
  }

  function renderSvgFromCommits(list) {
    const rowH = 26;
    const laneW = 18;
    const padX = 16;
    const padY = 16;
    let maxLanes = 1;
    for (const c of list) {
      if ((c.max_lanes || 1) > maxLanes) maxLanes = c.max_lanes;
    }
    const graphW = padX * 2 + maxLanes * laneW;
    const svgW = graphW + 880;
    const svgH = Math.max(1, list.length) * rowH + padY * 2;

    const svg = document.createElementNS(SVG_NS, "svg");
    svg.setAttribute("id", "dag-svg");
    svg.setAttribute("width", String(svgW));
    svg.setAttribute("height", String(svgH));
    svg.setAttribute("viewBox", `0 0 ${svgW} ${svgH}`);

    if (list.length === 0) {
      const empty = document.createElementNS(SVG_NS, "text");
      empty.setAttribute("x", "16");
      empty.setAttribute("y", "24");
      empty.setAttribute("font-size", "13");
      empty.setAttribute("fill", "#64748b");
      empty.textContent = "No matching commits";
      svg.appendChild(empty);
      dagWrap.replaceChildren(svg);
      return;
    }

    const rowIndexByOid = new Map();
    list.forEach((c, idx) => rowIndexByOid.set(c.oid, idx));

    list.forEach((c, rowIdx) => {
      const x1 = padX + c.lane * laneW;
      const y1 = padY + rowIdx * rowH;
      for (const pOid of c.parents || []) {
        const toRow = rowIndexByOid.get(pOid);
        if (toRow === undefined) continue;
        const toCol = list[toRow].lane;
        const x2 = padX + toCol * laneW;
        const y2 = padY + toRow * rowH;
        const path = document.createElementNS(SVG_NS, "path");
        const midY = Math.floor((y1 + y2) / 2);
        const d = x1 === x2
          ? `M ${x1} ${y1} L ${x2} ${y2}`
          : `M ${x1} ${y1} C ${x1} ${midY}, ${x2} ${midY}, ${x2} ${y2}`;
        path.setAttribute("d", d);
        path.setAttribute("fill", "none");
        path.setAttribute("stroke", PALETTE[(c.color || 0) % PALETTE.length]);
        path.setAttribute("stroke-width", "2");
        svg.appendChild(path);
      }
    });

    const textX = graphW + 8;
    list.forEach((c, rowIdx) => {
      const g = document.createElementNS(SVG_NS, "g");
      g.setAttribute("class", "dag-row");
      g.dataset.oid = c.oid;
      const cx = padX + c.lane * laneW;
      const cy = padY + rowIdx * rowH;

      const circle = document.createElementNS(SVG_NS, "circle");
      circle.setAttribute("cx", String(cx));
      circle.setAttribute("cy", String(cy));
      circle.setAttribute("r", "4.5");
      circle.setAttribute("fill", PALETTE[(c.color || 0) % PALETTE.length]);
      circle.setAttribute("stroke", "#ffffff");
      circle.setAttribute("stroke-width", "1.5");
      g.appendChild(circle);

      const text = document.createElementNS(SVG_NS, "text");
      text.setAttribute("x", String(textX));
      text.setAttribute("y", String(cy + 4));
      text.setAttribute("font-size", "12");
      text.setAttribute("font-family", "ui-monospace, SFMono-Regular, Menlo, monospace");

      const oidSpan = document.createElementNS(SVG_NS, "tspan");
      oidSpan.setAttribute("fill", "#475569");
      oidSpan.textContent = c.short_oid;
      text.appendChild(oidSpan);

      for (const r of c.refs || []) {
        const refSpan = document.createElementNS(SVG_NS, "tspan");
        refSpan.setAttribute("fill", "#1d4ed8");
        refSpan.textContent = ` [${r.label}]`;
        text.appendChild(refSpan);
      }

      const subjSpan = document.createElementNS(SVG_NS, "tspan");
      subjSpan.setAttribute("font-family", "sans-serif");
      subjSpan.setAttribute("fill", "#0f172a");
      subjSpan.textContent = ` ${c.subject}`;
      text.appendChild(subjSpan);

      g.appendChild(text);
      svg.appendChild(g);
    });

    dagWrap.replaceChildren(svg);
  }

  function renderCommitTable(list) {
    const frag = document.createDocumentFragment();
    for (const c of list) {
      const tr = document.createElement("tr");
      tr.className = "commit-row" + (c.oid === selectedOid ? " selected" : "");
      tr.dataset.oid = c.oid;

      const tdGraph = document.createElement("td");
      tdGraph.className = "col-graph";
      tdGraph.textContent = c.graph_prefix || "*";
      tr.appendChild(tdGraph);

      const tdOid = document.createElement("td");
      tdOid.className = "col-oid";
      tdOid.textContent = c.short_oid;
      tr.appendChild(tdOid);

      const tdSubj = document.createElement("td");
      tdSubj.className = "col-subj";
      for (const r of c.refs || []) {
        const span = document.createElement("span");
        span.className = `ref-badge ref-${r.kind}`;
        span.textContent = r.label;
        tdSubj.appendChild(span);
      }
      tdSubj.appendChild(document.createTextNode(c.subject));
      tr.appendChild(tdSubj);

      const tdAuthor = document.createElement("td");
      tdAuthor.className = "col-author";
      tdAuthor.textContent = c.author_name || c.author || "";
      tr.appendChild(tdAuthor);

      const tdDate = document.createElement("td");
      tdDate.className = "col-date";
      tdDate.textContent = c.author_date || "";
      tr.appendChild(tdDate);

      frag.appendChild(tr);
    }
    tbody.replaceChildren(frag);
    countBadge.textContent = list.length === 1 ? "1 commit" : `${list.length} commits`;
  }

  async function loadCommitDetail(oid) {
    if (!oid) {
      metaEl.textContent = "No commit selected.";
      diffEl.replaceChildren();
      fileListEl.replaceChildren();
      return;
    }
    selectedOid = oid;
    highlightSelection();

    const resp = await fetch(`/api/commit/${encodeURIComponent(oid)}`);
    if (!resp.ok) {
      metaEl.textContent = `Failed to load commit ${oid}`;
      return;
    }
    const d = await resp.json();

    metaEl.replaceChildren();
    const lines = [
      `Commit: ${d.oid}`,
      `Author: ${d.author} (${d.author_date})`,
      `Committer: ${d.committer} (${d.committer_date})`,
    ];
    if (d.parents && d.parents.length) {
      lines.push(`Parents: ${d.parents.join(", ")}`);
    }
    for (const line of lines) {
      const div = document.createElement("div");
      div.textContent = line;
      metaEl.appendChild(div);
    }
    const msgPre = document.createElement("pre");
    msgPre.textContent = d.message || "";
    metaEl.appendChild(msgPre);

    fileOffsets = new Map();
    for (const fo of d.file_offsets || []) {
      fileOffsets.set(fo.path, fo.offset);
    }

    const fileFrag = document.createDocumentFragment();
    for (const f of d.files || []) {
      const li = document.createElement("li");
      li.className = "file-item";
      li.dataset.path = f.path;
      const nameSpan = document.createElement("span");
      nameSpan.textContent = `${f.status} ${f.path}`;
      const statSpan = document.createElement("span");
      statSpan.className = "file-stat";
      statSpan.textContent = `+${f.insertions}/-${f.deletions}`;
      li.appendChild(nameSpan);
      li.appendChild(statSpan);
      fileFrag.appendChild(li);
    }
    fileListEl.replaceChildren(fileFrag);

    const diffFrag = document.createDocumentFragment();
    (d.diff_lines || []).forEach((line, idx) => {
      const div = document.createElement("div");
      let cls = "diff-line";
      if (line.startsWith("diff --git ") || line.startsWith("--- ") || line.startsWith("+++ ")) {
        cls += " diff-head";
      } else if (line.startsWith("@@")) {
        cls += " diff-hunk";
      } else if (line.startsWith("+")) {
        cls += " diff-add";
      } else if (line.startsWith("-")) {
        cls += " diff-del";
      }
      div.className = cls;
      div.dataset.line = String(idx);
      div.textContent = line.length ? line : " ";
      diffFrag.appendChild(div);
    });
    diffEl.replaceChildren(diffFrag);
    diffEl.scrollTop = 0;
  }

  async function refreshCommits() {
    const params = new URLSearchParams();
    if (searchBox.value.trim()) params.set("q", searchBox.value.trim());
    if (refSelect.value) params.set("ref", refSelect.value);
    const qs = params.toString();
    const resp = await fetch(qs ? `/api/commits?${qs}` : "/api/commits");
    if (!resp.ok) return;
    const data = await resp.json();
    commits = data.commits || [];
    renderSvgFromCommits(commits);
    renderCommitTable(commits);
    if (!commits.some((c) => c.oid === selectedOid)) {
      selectedOid = commits[0] ? commits[0].oid : "";
    }
    if (selectedOid) {
      await loadCommitDetail(selectedOid);
    } else {
      await loadCommitDetail("");
    }
  }

  tbody.addEventListener("click", (ev) => {
    const tr = ev.target.closest("tr.commit-row");
    if (tr && tr.dataset.oid) {
      loadCommitDetail(tr.dataset.oid);
    }
  });

  dagWrap.addEventListener("click", (ev) => {
    const g = ev.target.closest(".dag-row");
    if (g && g.dataset.oid) {
      loadCommitDetail(g.dataset.oid);
    }
  });

  fileListEl.addEventListener("click", (ev) => {
    const li = ev.target.closest("li.file-item");
    if (!li) return;
    for (const item of fileListEl.querySelectorAll("li.file-item")) {
      item.classList.toggle("active", item === li);
    }
    const offset = fileOffsets.get(li.dataset.path || "");
    if (offset !== undefined) {
      const target = diffEl.querySelector(`[data-line="${offset}"]`);
      if (target) {
        target.scrollIntoView({ block: "start" });
      }
    }
  });

  refSelect.addEventListener("change", () => {
    refreshCommits();
  });

  searchBox.addEventListener("input", () => {
    clearTimeout(debounceTimer);
    debounceTimer = setTimeout(refreshCommits, 120);
  });

  searchBox.addEventListener("keydown", (ev) => {
    if (ev.key === "Enter") {
      clearTimeout(debounceTimer);
      refreshCommits();
    }
  });

  document.addEventListener("keydown", (ev) => {
    const tag = (document.activeElement && document.activeElement.tagName) || "";
    if (tag === "INPUT" || tag === "SELECT" || tag === "TEXTAREA") return;
    if (!commits.length) return;
    const curIdx = commits.findIndex((c) => c.oid === selectedOid);
    if (ev.key === "j" || ev.key === "ArrowDown") {
      ev.preventDefault();
      const next = Math.min(commits.length - 1, curIdx < 0 ? 0 : curIdx + 1);
      loadCommitDetail(commits[next].oid);
    } else if (ev.key === "k" || ev.key === "ArrowUp") {
      ev.preventDefault();
      const prev = Math.max(0, curIdx <= 0 ? 0 : curIdx - 1);
      loadCommitDetail(commits[prev].oid);
    }
  });

  if (selectedOid) {
    loadCommitDetail(selectedOid);
  }
})();
"##;

#[cfg(test)]
mod tests {
    use super::*;
    use arks_object::{Commit, ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
    use arks_repo::Repository;
    use arks_store::ObjectStore;
    use std::io::BufReader;
    use tempfile::TempDir;

    fn sig(name: &str, ts: i64) -> Signature {
        Signature {
            name: name.to_string(),
            email: format!("{}@example.com", name.to_ascii_lowercase()),
            timestamp: ts,
            timezone: "+0000".to_string(),
        }
    }

    fn init_test_repo() -> (TempDir, Repository) {
        let tmp = TempDir::new().unwrap();
        let gd = tmp.path().join(".git");
        std::fs::create_dir_all(gd.join("objects")).unwrap();
        std::fs::create_dir_all(gd.join("refs/heads")).unwrap();
        std::fs::create_dir_all(gd.join("refs/tags")).unwrap();
        std::fs::write(gd.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        std::fs::write(
            gd.join("config"),
            b"[core]\n\trepositoryformatversion = 0\n\tbare = false\n",
        )
        .unwrap();
        let repo = Repository::open(&gd).unwrap();
        (tmp, repo)
    }

    fn put_commit(
        repo: &mut Repository,
        files: &[(&str, &[u8])],
        parents: Vec<arks_oid::Oid>,
        author: &str,
        ts: i64,
        msg: &str,
    ) -> arks_oid::Oid {
        let fmt = repo.object_format();
        let mut entries = Vec::new();
        for &(name, data) in files {
            let blob = repo
                .store_mut()
                .put(fmt, &RawObject::new(ObjectKind::Blob, data))
                .unwrap();
            entries.push(TreeEntry {
                mode: TreeMode::File,
                name: name.to_string(),
                oid: blob,
            });
        }
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        let tree_bytes = Tree { entries }.encode().unwrap();
        let tree = repo
            .store_mut()
            .put(fmt, &RawObject::new(ObjectKind::Tree, tree_bytes))
            .unwrap();
        let commit_bytes = Commit {
            tree,
            parents,
            author: sig(author, ts),
            committer: sig(author, ts),
            gpgsig: None,
            message: format!("{msg}\n"),
        }
        .encode()
        .unwrap();
        repo.store_mut()
            .put(fmt, &RawObject::new(ObjectKind::Commit, commit_bytes))
            .unwrap()
    }

    fn build_sample_model() -> (TempDir, GitkModel, arks_oid::Oid, arks_oid::Oid) {
        let (tmp, mut repo) = init_test_repo();
        let c1 = put_commit(
            &mut repo,
            &[("README.md", b"hello\n")],
            vec![],
            "Alice",
            1700000000,
            "initial commit",
        );
        let c2 = put_commit(
            &mut repo,
            &[("README.md", b"hello\n"), ("src.txt", b"line1\nline2\n")],
            vec![c1],
            "Bob",
            1700000100,
            "feat <script>alert(1)</script> widget",
        );
        repo.refs_mut()
            .update("refs/heads/main", &c2, None)
            .unwrap();
        repo.refs_mut().update("refs/tags/v1.0", &c1, None).unwrap();
        let mut model = GitkModel::load(repo, &GitkOpts::default()).unwrap();
        // Inject a synthetic ref badge with HTML/SVG metacharacters (since '<'/'>' are invalid in Windows ref filenames).
        let xss_badge = RefBadge {
            kind: RefKind::Tag,
            label: "v1.0<xss>".to_string(),
        };
        model.commits[1].refs.push(xss_badge.clone());
        model.all_refs.push(xss_badge);
        (tmp, model, c1, c2)
    }

    #[test]
    fn render_svg_escapes_xss_and_includes_oids_and_refs() {
        let (_tmp, model, c1, c2) = build_sample_model();
        let svg = render_svg(&model);
        assert!(svg.starts_with("<svg "));
        assert!(svg.contains("xmlns=\"http://www.w3.org/2000/svg\""));
        assert!(svg.contains(&model.commits[0].short_oid));
        assert!(svg.contains(&model.commits[1].short_oid));
        assert!(svg.contains(&c2.to_hex()));
        assert!(svg.contains(&c1.to_hex()));
        assert!(svg.contains("HEAD -&gt; main"));
        assert!(svg.contains("v1.0&lt;xss&gt;"));
        assert!(!svg.contains("<script>"));
        assert!(!svg.contains("<xss>"));
        assert!(svg.ends_with("</svg>\n"));
    }

    #[test]
    fn router_handles_all_routes_and_security_headers() {
        let (_tmp, model, _c1, c2) = build_sample_model();

        let index = route_request(&model, "/");
        assert_eq!(index.status, 200);
        assert_eq!(index.content_type, "text/html; charset=utf-8");
        let index_html = String::from_utf8(index.body.clone()).unwrap();
        assert!(index_html.contains("href=\"/app.css\""));
        assert!(index_html.contains("<script src=\"/app.js\""));
        assert!(index_html.contains("<svg id=\"dag-svg\""));
        assert!(!index_html.contains("<script>"));
        assert!(!index_html.contains("<script>alert(1)</script>"));

        // Verify serialized HTTP/1.1 response headers via loopback TcpStream pair.
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let mut client = TcpStream::connect(addr).unwrap();
            client
                .write_all(b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
                .unwrap();
            let mut resp_text = String::new();
            BufReader::new(client)
                .read_to_string(&mut resp_text)
                .unwrap();
            resp_text
        });
        let (mut server_stream, _) = listener.accept().unwrap();
        serve_connection(&model, &mut server_stream);
        drop(server_stream);
        let raw_http = handle.join().unwrap();
        assert!(raw_http.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(raw_http.contains(&format!("Content-Security-Policy: {CSP_HEADER}\r\n")));
        assert!(raw_http.contains("X-Content-Type-Options: nosniff\r\n"));
        assert!(raw_http.contains("X-Frame-Options: DENY\r\n"));
        assert!(raw_http.contains("Referrer-Policy: no-referrer\r\n"));
        assert!(raw_http.contains("Cross-Origin-Resource-Policy: same-origin\r\n"));
        assert!(raw_http.contains("Cache-Control: no-store\r\n"));
        assert!(raw_http.contains("Connection: close\r\n"));

        // Verify HEAD omits body while keeping Content-Length and security headers.
        let head_listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let head_addr = head_listener.local_addr().unwrap();
        let head_handle = std::thread::spawn(move || {
            let mut client = TcpStream::connect(head_addr).unwrap();
            client
                .write_all(b"HEAD /app.css HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
                .unwrap();
            let mut resp_text = String::new();
            BufReader::new(client)
                .read_to_string(&mut resp_text)
                .unwrap();
            resp_text
        });
        let (mut head_stream, _) = head_listener.accept().unwrap();
        serve_connection(&model, &mut head_stream);
        drop(head_stream);
        let head_http = head_handle.join().unwrap();
        assert!(head_http.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(head_http.ends_with("\r\n\r\n"));

        // Verify POST returns 405 Method Not Allowed with security headers.
        let post_listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let post_addr = post_listener.local_addr().unwrap();
        let post_handle = std::thread::spawn(move || {
            let mut client = TcpStream::connect(post_addr).unwrap();
            client
                .write_all(b"POST / HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
                .unwrap();
            let mut resp_text = String::new();
            BufReader::new(client)
                .read_to_string(&mut resp_text)
                .unwrap();
            resp_text
        });
        let (mut post_stream, _) = post_listener.accept().unwrap();
        serve_connection(&model, &mut post_stream);
        drop(post_stream);
        let post_http = post_handle.join().unwrap();
        assert!(post_http.starts_with("HTTP/1.1 405 Method Not Allowed\r\n"));
        assert!(post_http.contains(&format!("Content-Security-Policy: {CSP_HEADER}\r\n")));

        let css = route_request(&model, "/app.css");
        assert_eq!(css.status, 200);
        assert_eq!(css.content_type, "text/css; charset=utf-8");

        let js = route_request(&model, "/app.js");
        assert_eq!(js.status, 200);
        assert_eq!(js.content_type, "application/javascript; charset=utf-8");

        let svg = route_request(&model, "/graph.svg");
        assert_eq!(svg.status, 200);
        assert_eq!(svg.content_type, "image/svg+xml; charset=utf-8");

        let list = route_request(&model, "/api/commits?q=widget&ref=main");
        assert_eq!(list.status, 200);
        assert_eq!(list.content_type, "application/json; charset=utf-8");
        let list_val: Value = serde_json::from_slice(&list.body).unwrap();
        assert_eq!(list_val["commits"].as_array().unwrap().len(), 1);
        assert_eq!(list_val["commits"][0]["oid"], c2.to_hex());

        let detail = route_request(&model, &format!("/api/commit/{}", &c2.to_hex()[..8]));
        assert_eq!(detail.status, 200);
        assert_eq!(detail.content_type, "application/json; charset=utf-8");
        let detail_val: Value = serde_json::from_slice(&detail.body).unwrap();
        assert_eq!(detail_val["oid"], c2.to_hex());
        assert_eq!(detail_val["files"].as_array().unwrap().len(), 1);
        assert!(!detail_val["diff_lines"].as_array().unwrap().is_empty());
        assert_eq!(detail_val["file_offsets"][0]["path"], "src.txt");

        let missing = route_request(&model, "/nope");
        assert_eq!(missing.status, 404);

        let missing_commit = route_request(&model, "/api/commit/deadbeef");
        assert_eq!(missing_commit.status, 404);

        let zero_limit = route_request(&model, "/api/commits?limit=0");
        assert_eq!(zero_limit.status, 200);
        let zero_val: Value = serde_json::from_slice(&zero_limit.body).unwrap();
        assert_eq!(zero_val["commits"].as_array().unwrap().len(), 0);
        assert_eq!(zero_val["total"], 2);

        assert_eq!(
            route_request(&model, "/api/commit/../../etc/passwd").status,
            404
        );
        assert_eq!(
            route_request(&model, &format!("/api/commit/{}", &c2.to_hex()[..1])).status,
            404
        );
    }

    fn send_raw_http(model: &GitkModel, request: &[u8]) -> String {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let req = request.to_vec();
        let handle = std::thread::spawn(move || {
            let mut client = TcpStream::connect(addr).unwrap();
            client.write_all(&req).unwrap();
            let mut resp = String::new();
            BufReader::new(client).read_to_string(&mut resp).unwrap();
            resp
        });
        let (mut stream, _) = listener.accept().unwrap();
        serve_connection(model, &mut stream);
        drop(stream);
        handle.join().unwrap()
    }

    #[test]
    fn rejects_dns_rebinding_and_cross_site_requests() {
        let (_tmp, model, _c1, _c2) = build_sample_model();

        for bad_host in [
            "evil.example",
            "evil.example:8787",
            "127.0.0.1.evil.example",
            "localhost.evil.example",
            "192.168.1.5:8787",
        ] {
            let req = format!("GET /api/commits HTTP/1.1\r\nHost: {bad_host}\r\n\r\n");
            let resp = send_raw_http(&model, req.as_bytes());
            assert!(
                resp.starts_with("HTTP/1.1 403 Forbidden\r\n"),
                "host {bad_host} should be rejected: {resp}"
            );
        }

        // HTTP/1.1 without Host header -> 400 Bad Request.
        let no_host = send_raw_http(&model, b"GET / HTTP/1.1\r\n\r\n");
        assert!(no_host.starts_with("HTTP/1.1 400 Bad Request\r\n"));

        // Duplicate Host header -> 400 Bad Request.
        let dup_host = send_raw_http(
            &model,
            b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nHost: evil.example\r\n\r\n",
        );
        assert!(dup_host.starts_with("HTTP/1.1 400 Bad Request\r\n"));

        // Cross-site Origin and Sec-Fetch-Site -> 403 Forbidden.
        let bad_origin = send_raw_http(
            &model,
            b"GET /api/commits HTTP/1.1\r\nHost: 127.0.0.1:8787\r\nOrigin: https://evil.example\r\n\r\n",
        );
        assert!(bad_origin.starts_with("HTTP/1.1 403 Forbidden\r\n"));

        let cross_site = send_raw_http(
            &model,
            b"GET /api/commits HTTP/1.1\r\nHost: localhost:8787\r\nSec-Fetch-Site: cross-site\r\n\r\n",
        );
        assert!(cross_site.starts_with("HTTP/1.1 403 Forbidden\r\n"));

        // Valid loopback variants succeed.
        for good_host in ["127.0.0.1:8787", "localhost:8787", "[::1]:8787"] {
            let req = format!(
                "GET /api/commits HTTP/1.1\r\nHost: {good_host}\r\nOrigin: http://{good_host}\r\nSec-Fetch-Site: same-origin\r\n\r\n"
            );
            let resp = send_raw_http(&model, req.as_bytes());
            assert!(
                resp.starts_with("HTTP/1.1 200 OK\r\n"),
                "loopback host {good_host} should succeed: {resp}"
            );
        }
    }
}
