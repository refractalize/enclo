//! Update the designated Caddy server using optimistic concurrency.
use super::*;
use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::{header, Request, StatusCode};
use hyper_util::rt::TokioIo;
use serde_json::{json, Value};

impl Config {
    pub(in crate::connection) async fn preflight(&self) -> Result<()> {
        for endpoint in self.endpoints() {
            endpoint.listeners().await?;
            endpoint.routes().await?;
        }
        Ok(())
    }
}
impl Endpoint<'_> {
    async fn request(
        &self,
        suffix: &str,
        update: Option<(&str, &[Value])>,
    ) -> Result<(StatusCode, String, Vec<u8>)> {
        let path = format!("/config/apps/http/servers/{}{suffix}", self.server);
        let mut req = Request::builder()
            .uri(&path)
            .header(header::HOST, self.config.admin.to_string());
        let body = if let Some((etag, routes)) = update {
            req = req
                .method("PATCH")
                .header(header::IF_MATCH, etag)
                .header(header::CONTENT_TYPE, "application/json");
            serde_json::to_vec(routes)?
        } else {
            Vec::new()
        };
        let request = req.body(Full::new(Bytes::from(body)))?;
        tokio::time::timeout(Duration::from_secs(5), async {
            let socket = tokio::net::TcpStream::connect(self.config.admin).await?;
            let (mut client, connection) =
                hyper::client::conn::http1::handshake(TokioIo::new(socket)).await?;
            tokio::spawn(connection);
            let response = client.send_request(request).await?;
            let status = response.status();
            let etag = response
                .headers()
                .get(header::ETAG)
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_owned();
            let body = Limited::new(response.into_body(), 8 * 1024 * 1024)
                .collect()
                .await
                .map_err(|e| anyhow::anyhow!("{e}"))?
                .to_bytes();
            Ok::<_, anyhow::Error>((status, etag, body.to_vec()))
        })
        .await
        .context("Caddy admin request timed out")?
        .with_context(|| format!("Caddy admin {}{path}", self.config.admin))
    }

    async fn routes(&self) -> Result<(String, Vec<Value>)> {
        let (status, etag, bytes) = self.request("/routes", None).await?;
        ensure!(
            status == 200 && !etag.is_empty(),
            "Caddy admin {}: cannot read versioned routes for server {} (HTTP {status})",
            self.config.admin,
            self.server
        );
        Ok((
            etag,
            serde_json::from_slice(&bytes)
                .context("Caddy server needs a configured routes array")?,
        ))
    }

    pub(super) async fn listeners(&self) -> Result<Vec<SocketAddr>> {
        let (status, _, body) = self.request("/listen", None).await?;
        ensure!(
            status.is_success(),
            "Caddy admin {}: cannot read listener for server {} (HTTP {status})",
            self.config.admin,
            self.server
        );
        let listeners: Vec<String> = serde_json::from_slice(&body)?;
        let addresses = listeners
            .iter()
            .map(|addr| {
                addr.strip_prefix("tcp/")
                    .unwrap_or(addr)
                    .parse::<SocketAddr>()
                    .context("Caddy must listen on explicit loopback addresses")
            })
            .collect::<Result<Vec<_>>>()?;
        ensure!(
            !addresses.is_empty()
                && addresses
                    .iter()
                    .all(|s| s.ip().is_loopback() && s.port() == self.port),
            "Caddy server {} must listen only on explicit loopback addresses on port {}",
            self.server,
            self.port
        );
        Ok(addresses)
    }

    /// Replace this owner's exact-host routes while preserving concurrent changes.
    pub(super) async fn reconcile(
        &self,
        owner: &str,
        sites: &BTreeMap<String, &Path>,
    ) -> Result<()> {
        let desired = sites
            .iter()
            .map(|(hostname, socket)| {
                json!({
                    "@id": format!("{owner}{hostname}:{}", self.port),
                    "match": [{"host":[hostname]}],
                    "handle": [{
                        "handler":"reverse_proxy",
                        "stream_close_delay":"5m",
                        "upstreams":[{"dial":format!("unix/{}",socket.display())}]
                    }],
                    "terminal":true
                })
            })
            .collect::<Vec<_>>();
        let is_owned = |route: &Value| {
            route["@id"]
                .as_str()
                .is_some_and(|id| id.starts_with(owner))
        };
        for _ in 0..5 {
            let (etag, current) = self.routes().await?;
            let (owned, other): (Vec<_>, Vec<_>) = current.into_iter().partition(is_owned);
            for route in &other {
                let hosts = route["match"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|matcher| matcher["host"].as_array())
                    .flatten()
                    .filter_map(Value::as_str);
                for host in hosts {
                    ensure!(
                        !sites.contains_key(&host.to_ascii_lowercase()),
                        "hostname {host} already owned"
                    );
                }
            }
            if owned == desired {
                return Ok(());
            }
            let mut routes = desired.clone();
            routes.extend(other);
            let (status, _, body) = self.request("/routes", Some((&etag, &routes))).await?;
            if status == StatusCode::PRECONDITION_FAILED {
                continue;
            }
            ensure!(
                status.is_success(),
                "Caddy rejected route update (HTTP {status}): {}",
                String::from_utf8_lossy(&body)
            );
            return Ok(());
        }
        bail!("concurrent Caddy updates; retry publication")
    }
}
