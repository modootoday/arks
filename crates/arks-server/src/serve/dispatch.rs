use super::KEEP_ALIVE_IDLE_SECS;
use crate::error::ServerError;
use crate::http::{HttpRequest, HttpResponse};
use std::io::Write;

fn is_compressible_content_type(ct: &str) -> bool {
    let mime = ct
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    mime.starts_with("text/")
        || mime == "application/json"
        || mime == "application/problem+json"
        || mime == "application/javascript"
        || mime == "application/manifest+json"
        || mime == "application/linkset+json"
        || mime == "application/atom+xml"
        || mime == "image/svg+xml"
}

pub(super) fn maybe_gzip_response(resp: &mut HttpResponse, req: &HttpRequest) {
    if resp.body.len() < 1024
        || matches!(resp.status, 204 | 304)
        || crate::web::core::headers::is_git_wire_path(&req.path)
        || crate::dav::is_dav_method(&req.method)
        || !is_compressible_content_type(&resp.content_type)
    {
        return;
    }
    let accepts_gzip = req
        .header("accept-encoding")
        .is_some_and(|ae| ae.to_ascii_lowercase().contains("gzip"));
    if !accepts_gzip {
        return;
    }
    if resp
        .extra_headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("content-encoding"))
    {
        return;
    }
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    if enc.write_all(&resp.body).is_ok()
        && let Ok(compressed) = enc.finish()
        && compressed.len() < resp.body.len()
    {
        resp.body = compressed;
        resp.extra_headers
            .push(("Content-Encoding".into(), "gzip".into()));
        if let Some((_, v)) = resp
            .extra_headers
            .iter_mut()
            .find(|(k, _)| k.eq_ignore_ascii_case("vary"))
        {
            if !v.to_ascii_lowercase().contains("accept-encoding") {
                v.push_str(", Accept-Encoding");
            }
        } else {
            resp.extra_headers
                .push(("Vary".into(), "Accept-Encoding".into()));
        }
    }
}

pub(super) fn write_http_response<S: Write>(
    stream: &mut S,
    resp: &HttpResponse,
) -> Result<(), ServerError> {
    write_http_response_full(stream, resp, false, None, false)
}

#[cfg(test)]
pub(super) fn write_http_response_with_options<S: Write>(
    stream: &mut S,
    resp: &HttpResponse,
    is_https: bool,
    keep_alive_remaining: Option<usize>,
) -> Result<(), ServerError> {
    write_http_response_full(stream, resp, is_https, keep_alive_remaining, false)
}

pub(super) fn write_http_response_full<S: Write>(
    stream: &mut S,
    resp: &HttpResponse,
    is_https: bool,
    keep_alive_remaining: Option<usize>,
    is_head: bool,
) -> Result<(), ServerError> {
    let status_text = match resp.status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        207 => "Multi-Status",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        409 => "Conflict",
        412 => "Precondition Failed",
        413 => "Payload Too Large",
        415 => "Unsupported Media Type",
        422 => "Unprocessable Entity",
        423 => "Locked",
        428 => "Precondition Required",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        503 => "Service Unavailable",
        507 => "Insufficient Storage",
        _ => "Error",
    };
    let conn_header = match keep_alive_remaining {
        Some(rem) => format!(
            "Connection: keep-alive\r\nKeep-Alive: timeout={KEEP_ALIVE_IDLE_SECS}, max={rem}\r\n"
        ),
        None => "Connection: close\r\n".to_string(),
    };
    let mut header = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\n{}",
        resp.status,
        status_text,
        resp.content_type,
        resp.body.len(),
        conn_header
    );
    if let Some(ref wa) = resp.www_authenticate {
        header.push_str(&format!("WWW-Authenticate: {wa}\r\n"));
    }
    let mut has_csp = false;
    let mut has_pp = false;
    let mut has_coop = false;
    let mut has_corp = false;
    let mut has_xcto = false;
    let mut has_xfo = false;
    let mut has_rp = false;
    let mut has_hsts = false;
    let is_html = resp.content_type.starts_with("text/html");
    for (k, v) in &resp.extra_headers {
        if k.eq_ignore_ascii_case("content-security-policy") {
            has_csp = true;
            if is_html && is_https && !v.contains("upgrade-insecure-requests") {
                header.push_str(&format!("{k}: {v}; upgrade-insecure-requests\r\n"));
                continue;
            }
        } else if k.eq_ignore_ascii_case("permissions-policy") {
            has_pp = true;
        } else if k.eq_ignore_ascii_case("cross-origin-opener-policy") {
            has_coop = true;
        } else if k.eq_ignore_ascii_case("cross-origin-resource-policy") {
            has_corp = true;
        } else if k.eq_ignore_ascii_case("x-content-type-options") {
            has_xcto = true;
        } else if k.eq_ignore_ascii_case("x-frame-options") {
            has_xfo = true;
        } else if k.eq_ignore_ascii_case("referrer-policy") {
            has_rp = true;
        } else if k.eq_ignore_ascii_case("strict-transport-security") {
            has_hsts = true;
        }
        header.push_str(&format!("{k}: {v}\r\n"));
    }
    if is_html {
        if !has_csp {
            let csp = if is_https {
                crate::web::core::headers::WEB_UI_CSP_HTTPS
            } else {
                crate::web::core::headers::WEB_UI_CSP
            };
            header.push_str(&format!("Content-Security-Policy: {csp}\r\n"));
        }
        if !has_pp {
            header.push_str(&format!(
                "Permissions-Policy: {}\r\n",
                crate::web::core::headers::PERMISSIONS_POLICY
            ));
        }
        if !has_coop {
            header.push_str(&format!(
                "Cross-Origin-Opener-Policy: {}\r\n",
                crate::web::core::headers::COOP
            ));
        }
        if !has_corp {
            header.push_str(&format!(
                "Cross-Origin-Resource-Policy: {}\r\n",
                crate::web::core::headers::CORP
            ));
        }
        if !has_xcto {
            header.push_str(&format!(
                "X-Content-Type-Options: {}\r\n",
                crate::web::core::headers::X_CONTENT_TYPE_OPTIONS
            ));
        }
        if !has_xfo {
            header.push_str(&format!(
                "X-Frame-Options: {}\r\n",
                crate::web::core::headers::X_FRAME_OPTIONS
            ));
        }
        if !has_rp {
            header.push_str(&format!(
                "Referrer-Policy: {}\r\n",
                crate::web::core::headers::REFERRER_POLICY
            ));
        }
    }
    if is_https && !has_hsts {
        header.push_str(&format!(
            "Strict-Transport-Security: {}\r\n",
            crate::web::core::headers::HSTS
        ));
    }
    header.push_str("\r\n");
    if is_head || resp.status == 204 || resp.status == 304 {
        stream.write_all(header.as_bytes())?;
    } else if resp.body.len() <= 64 * 1024 {
        let mut combined = Vec::with_capacity(header.len() + resp.body.len());
        combined.extend_from_slice(header.as_bytes());
        combined.extend_from_slice(&resp.body);
        stream.write_all(&combined)?;
    } else {
        stream.write_all(header.as_bytes())?;
        stream.write_all(&resp.body)?;
    }
    stream.flush()?;
    Ok(())
}
