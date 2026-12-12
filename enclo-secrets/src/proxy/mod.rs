pub mod auth;
pub mod connect;
pub mod dest;
pub mod inject;
pub mod plain;

use std::sync::Arc;
use ::http::{Method, Request, Response, StatusCode};
use http_body_util::BodyExt;
use bytes::Bytes;
use hyper::body::Incoming;

use crate::config::Config;
use crate::store::StoreStack;
use crate::tls::TlsState;
use auth::ProxyAuth;
use plain::BoxResponse;

pub async fn handle_request(
    mut req: Request<Incoming>,
    config: Arc<Config>,
    store: Arc<StoreStack>,
    tls: Arc<TlsState>,
    proxy_auth: Option<Arc<ProxyAuth>>,
) -> Result<BoxResponse, hyper::Error> {
    if let Some(auth) = &proxy_auth {
        if !auth.verify(&req) {
            return Ok(auth::proxy_auth_required());
        }
    }

    // Credentials for this proxy must never be forwarded to an upstream server.
    req.headers_mut().remove(::http::header::PROXY_AUTHORIZATION);

    if req.method() == Method::CONNECT {
        Ok(handle_connect(req, config, store, tls).await)
    } else {
        Ok(plain::handle(req, config, store).await)
    }
}

async fn handle_connect(
    req: Request<Incoming>,
    config: Arc<Config>,
    store: Arc<StoreStack>,
    tls: Arc<TlsState>,
) -> BoxResponse {
    let Some((host, port)) = parse_connect_authority(req.uri()) else {
        return error_response(StatusCode::BAD_REQUEST, "invalid CONNECT authority");
    };

    // Resolve, check and connect before accepting the tunnel, so refused
    // destinations are reported to the client and the checked address is
    // the one used.
    let upstream = match dest::connect(&host, port, &config.proxy).await {
        Ok(stream) => stream,
        Err(error) => return destination_error(&host, port, error),
    };

    tokio::spawn(async move {
        match hyper::upgrade::on(req).await {
            Ok(upgraded) => {
                connect::tunnel(upgraded, upstream, host, port, config, store, tls).await;
            }
            Err(e) => tracing::warn!("upgrade error: {e}"),
        }
    });

    connect::accepted()
}

fn parse_connect_authority(uri: &::http::Uri) -> Option<(String, u16)> {
    let authority = uri.authority()?;
    if authority.as_str().contains('@') || authority.host().is_empty() {
        return None;
    }
    let host = dest::normalize_host(authority.host());
    let port = authority.port_u16().unwrap_or(443);
    Some((host, port))
}

/// Requires any `Host` header to name `host:port` (case-insensitively, with
/// `default_port` implied when the header has none).
pub(crate) fn check_host_header(
    headers: &::http::HeaderMap,
    host: &str,
    port: u16,
    default_port: u16,
) -> Result<(), &'static str> {
    let mut values = headers.get_all(::http::header::HOST).iter();
    let Some(value) = values.next() else {
        return Ok(());
    };
    if values.next().is_some() {
        return Err("multiple Host headers");
    }
    let authority: ::http::uri::Authority = value
        .to_str()
        .ok()
        .and_then(|v| v.parse().ok())
        .ok_or("invalid Host header")?;
    if authority.as_str().contains('@') {
        return Err("invalid Host header");
    }
    if dest::normalize_host(authority.host()) != host
        || authority.port_u16().unwrap_or(default_port) != port
    {
        return Err("Host header does not match request target");
    }
    Ok(())
}

/// The `host[:port]` form of a destination for a `Host` header.
pub(crate) fn host_header_value(host: &str, port: u16, default_port: u16) -> String {
    let host = if host.contains(':') { format!("[{host}]") } else { host.to_string() };
    if port == default_port { host } else { format!("{host}:{port}") }
}

/// Maps a destination failure to a generic client response; details are
/// logged locally only.
pub(crate) fn destination_error(host: &str, port: u16, error: dest::DestinationError) -> BoxResponse {
    match error {
        dest::DestinationError::Forbidden => error_response(
            StatusCode::FORBIDDEN,
            "destination not permitted by proxy policy",
        ),
        dest::DestinationError::Unreachable(detail) => {
            tracing::warn!(host, port, error = detail.as_str(), "proxy upstream connection failed");
            error_response(StatusCode::BAD_GATEWAY, "upstream connection failed")
        }
    }
}

pub(super) fn strip_hop_by_hop(headers: &mut ::http::HeaderMap) {
    for name in &[
        ::http::header::CONNECTION,
        ::http::header::TRANSFER_ENCODING,
        ::http::header::TE,
        ::http::header::TRAILER,
        ::http::header::UPGRADE,
        ::http::header::HeaderName::from_static("proxy-connection"),
        ::http::header::HeaderName::from_static("keep-alive"),
    ] {
        headers.remove(name);
    }
}

pub(crate) fn error_response(status: StatusCode, msg: &str) -> BoxResponse {
    let body = http_body_util::Full::new(Bytes::from(format!("{msg}\n")))
        .map_err(|e| match e {})
        .boxed();
    Response::builder().status(status).body(body).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(values: &[&str]) -> ::http::HeaderMap {
        let mut map = ::http::HeaderMap::new();
        for value in values {
            map.append(::http::header::HOST, value.parse().unwrap());
        }
        map
    }

    #[test]
    fn host_header_must_match_target() {
        assert!(check_host_header(&headers(&[]), "example.com", 80, 80).is_ok());
        assert!(check_host_header(&headers(&["Example.COM"]), "example.com", 80, 80).is_ok());
        assert!(check_host_header(&headers(&["example.com:80"]), "example.com", 80, 80).is_ok());
        assert!(check_host_header(&headers(&["example.com:8080"]), "example.com", 8080, 80).is_ok());
        assert!(check_host_header(&headers(&["[::1]:8080"]), "::1", 8080, 80).is_ok());
        for (value, port) in [
            ("api.github.com", 80),
            ("example.com:8080", 80),
            ("example.com", 8080),
            ("user@example.com", 80),
            ("example.com/evil", 80),
        ] {
            assert!(check_host_header(&headers(&[value]), "example.com", port, 80).is_err(), "{value}");
        }
        assert!(check_host_header(&headers(&["example.com", "example.com"]), "example.com", 80, 80).is_err());
    }

    #[test]
    fn connect_authority_is_normalized() {
        let uri: ::http::Uri = "API.Example.com:8443".parse().unwrap();
        assert_eq!(parse_connect_authority(&uri), Some(("api.example.com".into(), 8443)));
        let uri: ::http::Uri = "[::1]:443".parse().unwrap();
        assert_eq!(parse_connect_authority(&uri), Some(("::1".into(), 443)));
    }

    #[test]
    fn host_header_values_round_trip() {
        assert_eq!(host_header_value("example.com", 80, 80), "example.com");
        assert_eq!(host_header_value("example.com", 81, 80), "example.com:81");
        assert_eq!(host_header_value("::1", 81, 80), "[::1]:81");
    }
}
