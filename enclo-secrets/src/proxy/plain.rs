use ::http::{Request, Response, StatusCode};
use bytes::Bytes;
use http_body_util::{combinators::BoxBody, BodyExt};
use hyper::body::Incoming;
use hyper_util::rt::TokioIo;
use std::sync::Arc;

use super::{dest, error_response, inject};
use crate::config::Config;
use crate::store::StoreStack;

pub type BoxResponse = Response<BoxBody<Bytes, hyper::Error>>;

/// The upstream of a plain (non-CONNECT) proxy request.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Target {
    pub host: String,
    pub port: u16,
}

/// Derives the destination from the absolute-form `http://` request URI,
/// the only form a forward proxy may route. A `Host` header, if any, must
/// name the same authority so that policy and upstream agree.
pub(crate) fn target<B>(req: &Request<B>) -> Result<Target, &'static str> {
    let uri = req.uri();
    if uri.scheme() != Some(&::http::uri::Scheme::HTTP) {
        return Err("proxy requests require an absolute http:// URI");
    }
    let authority = uri.authority().ok_or("proxy request URI has no authority")?;
    if authority.as_str().contains('@') || authority.host().is_empty() {
        return Err("invalid proxy request authority");
    }
    let host = dest::normalize_host(authority.host());
    let port = authority.port_u16().unwrap_or(80);
    super::check_host_header(req.headers(), &host, port, 80)?;
    Ok(Target { host, port })
}

pub async fn handle(
    mut req: Request<Incoming>,
    config: Arc<Config>,
    store: Arc<StoreStack>,
) -> BoxResponse {
    let Target { host, port } = match target(&req) {
        Ok(target) => target,
        Err(message) => return error_response(StatusCode::BAD_REQUEST, message),
    };

    let path = req.uri().path().to_string();
    let method = req.method().clone();
    // Credentials are never injected into plaintext requests; rules are
    // still evaluated against the host the request is actually sent to.
    if let Err(e) = inject::inject(&host, &path, false, &method, req.headers_mut(), &config, &store).await {
        tracing::warn!(host, error = e.as_str(), "credential injection failed");
        return error_response(StatusCode::BAD_GATEWAY, "credential injection failed");
    }

    let stream = match dest::connect(&host, port, &config.proxy).await {
        Ok(stream) => stream,
        Err(error) => return super::destination_error(&host, port, error),
    };

    // Forward in origin form with a Host header naming the checked target.
    let origin = req
        .uri()
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or("/")
        .parse()
        .unwrap_or_else(|_| ::http::Uri::from_static("/"));
    *req.uri_mut() = origin;
    super::strip_hop_by_hop(req.headers_mut());
    if !req.headers().contains_key(::http::header::HOST) {
        match super::host_header_value(&host, port, 80).parse() {
            Ok(value) => {
                req.headers_mut().insert(::http::header::HOST, value);
            }
            Err(_) => return error_response(StatusCode::BAD_REQUEST, "invalid proxy request authority"),
        }
    }

    let (mut sender, connection) = match hyper::client::conn::http1::handshake(TokioIo::new(stream)).await {
        Ok(pair) => pair,
        Err(e) => {
            tracing::warn!(host, port, error = %e, "upstream handshake failed");
            return error_response(StatusCode::BAD_GATEWAY, "upstream connection failed");
        }
    };
    tokio::spawn(async move {
        if let Err(e) = connection.await {
            tracing::debug!("plain upstream connection error: {e}");
        }
    });

    match sender.send_request(req).await {
        Ok(resp) => {
            let (parts, body) = resp.into_parts();
            Response::from_parts(parts, body.boxed())
        }
        Err(e) => {
            tracing::warn!(host, port, error = %e, "upstream request failed");
            error_response(StatusCode::BAD_GATEWAY, "upstream request failed")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(uri: &str, host: Option<&str>) -> Request<()> {
        let mut builder = Request::builder().uri(uri);
        if let Some(host) = host {
            builder = builder.header("host", host);
        }
        builder.body(()).unwrap()
    }

    #[test]
    fn target_comes_from_the_absolute_uri() {
        assert_eq!(
            target(&request("http://API.example.com/x", None)).unwrap(),
            Target { host: "api.example.com".into(), port: 80 }
        );
        assert_eq!(
            target(&request("http://example.com:8080/x", Some("EXAMPLE.com:8080"))).unwrap(),
            Target { host: "example.com".into(), port: 8080 }
        );
        assert_eq!(
            target(&request("http://[::1]:81/", Some("[::1]:81"))).unwrap(),
            Target { host: "::1".into(), port: 81 }
        );
    }

    #[test]
    fn host_header_cannot_redirect_rule_matching() {
        // The rule would match the Host header, but the request goes elsewhere.
        assert!(target(&request("http://attacker.example/", Some("api.github.com"))).is_err());
        assert!(target(&request("http://example.com/", Some("example.com:8080"))).is_err());
    }

    #[test]
    fn non_absolute_or_non_http_targets_are_rejected() {
        for uri in ["/path", "https://example.com/", "http://user@example.com/", "example.com:80"] {
            assert!(target(&request(uri, Some("example.com"))).is_err(), "{uri}");
        }
    }
}
