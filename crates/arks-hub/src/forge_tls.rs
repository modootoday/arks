//! What the forge API offers over TLS.

use rustls::ServerConfig;
use std::sync::Arc;

/// `tls` as the forge API has to offer it: it speaks HTTP/1.1 and nothing else, while
/// the configuration can come from a listener that also speaks HTTP/2 (RFC 7301).
pub(crate) fn http1_only(tls: &ServerConfig) -> Arc<ServerConfig> {
    let mut tls = tls.clone();
    tls.alpn_protocols = vec![b"http/1.1".to_vec()];
    Arc::new(tls)
}
