//! Host-loopback TCP listeners backed by a stream-local forward on the SSH master.
use super::*;
use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    num::NonZeroU16,
    sync::Arc,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, UnixListener, UnixStream},
    sync::{Mutex, OwnedSemaphorePermit, Semaphore},
    task::{JoinHandle, JoinSet},
};

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub enabled: bool,
    /// Host loopback ports the target may bind, as `"8000-8999"` or `3000`.
    /// Empty allows any unprivileged port other than reserved host services.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub host_ports: Vec<PortRange>,
}
impl Config {
    pub(super) fn validate(&self) -> Result<()> {
        for range in &self.host_ports {
            ensure!(
                range.first >= MIN_HOST_PORT,
                "services.tunnel.host_ports {range} includes privileged ports; use ports {MIN_HOST_PORT} or above"
            );
        }
        Ok(())
    }
}

/// Ports below this are never bound for the target, even when allowed.
const MIN_HOST_PORT: u16 = 1024;
/// Caddy's default admin endpoint, reserved even without web publishing.
const CADDY_ADMIN_PORT: u16 = 2019;

/// An inclusive host port range from `services.tunnel.host_ports`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(try_from = "PortSpec", into = "String")]
pub struct PortRange {
    first: u16,
    last: u16,
}
#[derive(Deserialize)]
#[serde(untagged)]
enum PortSpec {
    Number(u16),
    Text(String),
}
impl TryFrom<PortSpec> for PortRange {
    type Error = String;
    fn try_from(spec: PortSpec) -> Result<Self, String> {
        let text = match spec {
            PortSpec::Number(port) => port.to_string(),
            PortSpec::Text(text) => text,
        };
        let port = |s: &str| {
            s.trim()
                .parse::<u16>()
                .ok()
                .filter(|p| *p > 0)
                .ok_or_else(|| {
                    format!("invalid tunnel host port range {text:?}: use PORT or FIRST-LAST")
                })
        };
        let (first, last) = match text.split_once('-') {
            Some((first, last)) => (port(first)?, port(last)?),
            None => (port(&text)?, port(&text)?),
        };
        if first > last {
            return Err(format!(
                "invalid tunnel host port range {text:?}: FIRST exceeds LAST"
            ));
        }
        Ok(Self { first, last })
    }
}
impl From<PortRange> for String {
    fn from(range: PortRange) -> Self {
        range.to_string()
    }
}
impl std::fmt::Display for PortRange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.first == self.last {
            write!(f, "{}", self.first)
        } else {
            write!(f, "{}-{}", self.first, self.last)
        }
    }
}

/// Which host loopback ports the target may ask the supervisor to bind.
#[derive(Clone, Debug, Default)]
pub(super) struct Policy {
    allowed: Vec<PortRange>,
    reserved: Vec<u16>,
}
impl Policy {
    pub(super) fn new(config: &Config, reserved: impl IntoIterator<Item = u16>) -> Self {
        let mut reserved: Vec<u16> = reserved.into_iter().collect();
        reserved.push(CADDY_ADMIN_PORT);
        reserved.sort_unstable();
        reserved.dedup();
        Self {
            allowed: config.host_ports.clone(),
            reserved,
        }
    }
    fn check(&self, host: u16) -> Result<()> {
        ensure!(
            host >= MIN_HOST_PORT,
            "host port {host} is privileged; tunnels use host ports {MIN_HOST_PORT} or above"
        );
        ensure!(
            !self.reserved.contains(&host),
            "host port {host} is reserved for a host service"
        );
        ensure!(
            self.allowed.is_empty()
                || self
                    .allowed
                    .iter()
                    .any(|r| (r.first..=r.last).contains(&host)),
            "host port {host} is not allowed by services.tunnel.host_ports ({})",
            self.allowed
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        );
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
enum Request {
    Start {
        port: NonZeroU16,
        host_port: Option<NonZeroU16>,
    },
    Serve {
        port: NonZeroU16,
        host_port: Option<NonZeroU16>,
    },
    Stop {
        host_port: NonZeroU16,
    },
    List,
}

struct Tunnel {
    socket: PathBuf,
    target_port: u16,
    endpoints: Vec<SocketAddr>,
    leased: bool,
    listeners: JoinSet<()>,
}
impl Tunnel {
    fn endpoint(&self) -> String {
        if self.endpoints.len() == 2 {
            format!("localhost:{}", self.endpoints[0].port())
        } else {
            self.endpoints[0].to_string()
        }
    }
}

async fn relay(listener: TcpListener, socket: PathBuf) {
    let mut clients = JoinSet::new();
    loop {
        tokio::select! {
            result = listener.accept() => match result {
                Ok((mut client, _)) => {
                    let socket = socket.clone();
                    clients.spawn(async move {
                        let mut upstream = UnixStream::connect(socket).await?;
                        tokio::io::copy_bidirectional(&mut client, &mut upstream).await
                    });
                }
                Err(error) => {
                    tracing::warn!(%error, "accept tunnel connection");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            },
            Some(result) = clients.join_next() => {
                if let Ok(Err(error)) = result {
                    tracing::debug!(%error, "tunnel stream ended");
                }
            }
        }
    }
}

struct Registry {
    runtime: Runtime,
    target: String,
    policy: Policy,
    tunnels: BTreeMap<u16, Tunnel>,
    next_socket: u64,
}
impl Registry {
    async fn forward(&self, op: &str, host: u16, target: u16, socket: &Path) -> Result<()> {
        ensure!(
            socket.as_os_str().as_encoded_bytes().len() < 104
                && !socket.to_string_lossy().contains(':'),
            "unusable tunnel socket path"
        );
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            self.runtime
                .control_command(op)
                .arg("-L")
                .arg(format!("{}:localhost:{target}", socket.display()))
                .arg(&self.target)
                .output(),
        )
        .await??;
        ensure!(
            result.status.success(),
            "SSH {op} for tunnel port {host} failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        Ok(())
    }
    async fn add(&mut self, host: u16, target: u16, leased: bool) -> Result<String> {
        self.policy.check(host)?;
        if let Some(tunnel) = self.tunnels.get(&host) {
            ensure!(
                !leased && !tunnel.leased && tunnel.target_port == target,
                "host port {host} already registered"
            );
            return Ok(tunnel.endpoint());
        }
        let mut bound = Vec::new();
        for ip in [
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            IpAddr::V6(Ipv6Addr::LOCALHOST),
        ] {
            let addr = SocketAddr::new(ip, host);
            match TcpListener::bind(addr).await {
                Ok(listener) => bound.push((addr, listener)),
                Err(e)
                    if matches!(
                        e.raw_os_error(),
                        Some(libc::EAFNOSUPPORT | libc::EPROTONOSUPPORT | libc::EADDRNOTAVAIL)
                    ) =>
                {
                    continue
                }
                Err(e) => return Err(e).with_context(|| format!("bind tunnel listener {addr}")),
            }
        }
        ensure!(
            !bound.is_empty(),
            "no available loopback address for host port {host}"
        );
        // A fresh pathname avoids reusing an uncertain mux operation after a timeout.
        let socket = self
            .runtime
            .dir
            .join("tunnel-data")
            .join(self.next_socket.to_string());
        self.next_socket += 1;
        self.forward("forward", host, target, &socket).await?;
        let mut tunnel = Tunnel {
            socket: socket.clone(),
            target_port: target,
            leased,
            endpoints: Vec::new(),
            listeners: JoinSet::new(),
        };
        for (addr, listener) in bound {
            tunnel.endpoints.push(addr);
            tunnel.listeners.spawn(relay(listener, socket.clone()));
        }
        let endpoint = tunnel.endpoint();
        self.tunnels.insert(host, tunnel);
        Ok(endpoint)
    }
    async fn remove(&mut self, host: u16) -> Result<()> {
        let mut tunnel = self.tunnels.remove(&host).context("unknown tunnel")?;
        tunnel.listeners.shutdown().await;
        let result = self
            .forward("cancel", host, tunnel.target_port, &tunnel.socket)
            .await;
        let _ = fs::remove_file(tunnel.socket);
        result
    }
    async fn handle(&mut self, request: Request) -> Result<(String, Option<u16>)> {
        let leased = matches!(request, Request::Serve { .. });
        match request {
            Request::Start { port, host_port } | Request::Serve { port, host_port } => {
                let host = host_port.unwrap_or(port).get();
                Ok((
                    self.add(host, port.get(), leased).await?,
                    leased.then_some(host),
                ))
            }
            Request::Stop { host_port } => {
                let host = host_port.get();
                ensure!(
                    !self.tunnels.get(&host).context("unknown tunnel")?.leased,
                    "stop the serve process that owns this tunnel"
                );
                self.remove(host).await?;
                Ok((String::new(), None))
            }
            Request::List => Ok((
                self.tunnels
                    .values()
                    .map(|t| {
                        let endpoints = t
                            .endpoints
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join(",");
                        format!(
                            "{endpoints}\tlocalhost:{}\t{}",
                            t.target_port,
                            if t.leased { "leased" } else { "persistent" }
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
                None,
            )),
        }
    }
}

async fn client(
    reg: Arc<Mutex<Registry>>,
    socket: UnixStream,
    request_slot: OwnedSemaphorePermit,
) -> Result<()> {
    let mut stream = BufReader::new(socket);
    let mut bytes = Vec::new();
    tokio::time::timeout(
        Duration::from_secs(5),
        (&mut stream).take(2048).read_until(b'\n', &mut bytes),
    )
    .await??;
    ensure!(bytes.last() == Some(&b'\n'), "incomplete tunnel request");
    let request = serde_json::from_slice(&bytes)?;
    let (reply, lease) = match reg.lock().await.handle(request).await {
        Ok((output, lease)) => (serde_json::json!({"output":output}), lease),
        Err(error) => (serde_json::json!({"error":format!("{error:#}")}), None),
    };
    let written = stream
        .get_mut()
        .write_all(format!("{reply}\n").as_bytes())
        .await;
    // A foreground lease may last indefinitely. It must not block new list/stop requests.
    drop(request_slot);
    if let Some(host) = lease {
        if written.is_ok() {
            let _ = stream.read_u8().await;
        }
        reg.lock().await.remove(host).await?;
    }
    Ok(written?)
}

pub(super) struct Service {
    registry: Arc<Mutex<Registry>>,
    task: JoinHandle<()>,
}
impl Drop for Service {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Service {
    pub(super) async fn start(
        runtime: &Runtime,
        target: &str,
        policy: Policy,
        persistent: &BTreeMap<u16, u16>,
    ) -> Result<Self> {
        let path = runtime.dir.join("tunnel-control");
        if path.exists() {
            fs::remove_file(&path)?;
        }
        let listener = UnixListener::bind(path)?;
        // Only this generation can own the runtime and its SSH master at startup.
        let data = runtime.dir.join("tunnel-data");
        fs::create_dir_all(&data)?;
        for entry in fs::read_dir(&data)? {
            use std::os::unix::fs::FileTypeExt;
            let entry = entry?;
            if entry.file_type()?.is_socket()
                && entry.file_name().to_string_lossy().parse::<u64>().is_ok()
            {
                fs::remove_file(entry.path())?;
            }
        }
        let mut registry = Registry {
            runtime: runtime.clone(),
            target: target.into(),
            policy,
            tunnels: BTreeMap::new(),
            next_socket: 0,
        };
        // Restoring after reload or transport loss is best effort: a port taken
        // meanwhile, or no longer allowed, drops only that tunnel.
        for (&host, &target_port) in persistent {
            if let Err(error) = registry.add(host, target_port, false).await {
                tracing::warn!(
                    host_port = host,
                    target_port,
                    error = format!("{error:#}"),
                    "could not restore tunnel; dropping it"
                );
            }
        }
        let registry = Arc::new(Mutex::new(registry));
        let shared = registry.clone();
        let task = tokio::spawn(async move {
            let mut clients = JoinSet::new();
            let slots = Arc::new(Semaphore::new(128));
            loop {
                tokio::select! {
                    accepted = listener.accept() => match accepted {
                        Ok((stream, _)) => {
                            let slot = slots.clone().acquire_owned().await.expect("semaphore stays open");
                            clients.spawn(client(shared.clone(), stream, slot));
                        }
                        Err(error) => {
                            tracing::warn!(%error, "accept tunnel registration");
                            tokio::time::sleep(Duration::from_millis(100)).await;
                        }
                    },
                    Some(result) = clients.join_next() => {
                        if let Ok(Err(error)) = result { tracing::debug!(%error, "tunnel registration ended"); }
                    }
                }
            }
        });
        Ok(Self { registry, task })
    }
    pub(super) async fn stop(mut self) -> BTreeMap<u16, u16> {
        // Finish any registration in progress before stopping the request handlers.
        let mut reg = self.registry.lock().await;
        self.task.abort();
        let _ = (&mut self.task).await;
        let mut persistent = BTreeMap::new();
        for (host, mut tunnel) in std::mem::take(&mut reg.tunnels) {
            tunnel.listeners.shutdown().await;
            if !tunnel.leased {
                persistent.insert(host, tunnel.target_port);
            }
            // The supervisor terminates the SSH master immediately after shutdown.
            let _ = fs::remove_file(tunnel.socket);
        }
        let _ = fs::remove_file(reg.runtime.dir.join("tunnel-control"));
        persistent
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_port_ranges_parse_and_round_trip() {
        let config: Config =
            toml::from_str("enabled = true\nhost_ports = ['8000-8999', 3000, ' 4000 ']").unwrap();
        config.validate().unwrap();
        assert_eq!(
            config
                .host_ports
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            ["8000-8999", "3000", "4000"]
        );
        assert_eq!(
            toml::to_string(&config).unwrap(),
            "enabled = true\nhost_ports = [\"8000-8999\", \"3000\", \"4000\"]\n"
        );
        // Profiles without the setting keep their previous serialized form.
        let plain: Config = toml::from_str("enabled = true").unwrap();
        assert_eq!(toml::to_string(&plain).unwrap(), "enabled = true\n");
        for invalid in ["'0'", "'9-8'", "'a'", "'1-'", "'70000'", "-1"] {
            assert!(
                toml::from_str::<Config>(&format!("enabled = true\nhost_ports = [{invalid}]"))
                    .is_err(),
                "{invalid}"
            );
        }
        let privileged: Config =
            toml::from_str("enabled = true\nhost_ports = ['80-9000']").unwrap();
        assert!(privileged.validate().is_err());
    }

    #[test]
    fn policy_rejects_privileged_reserved_and_unlisted_ports() {
        let open = Policy::new(&toml::from_str("enabled = true").unwrap(), [2999]);
        open.check(8080).unwrap();
        open.check(1024).unwrap();
        for port in [1, 22, 80, 443, 1023, CADDY_ADMIN_PORT, 2999] {
            assert!(open.check(port).is_err(), "{port}");
        }
        let listed = Policy::new(
            &toml::from_str("enabled = true\nhost_ports = ['8000-8999', '3000', '2000-2100']")
                .unwrap(),
            [],
        );
        for port in [8000, 8999, 3000, 2000, 2100] {
            listed.check(port).unwrap();
        }
        for port in [7999, 9000, 3001, 5432, CADDY_ADMIN_PORT] {
            assert!(listed.check(port).is_err(), "{port}");
        }
    }
}
