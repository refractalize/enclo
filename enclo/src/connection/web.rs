//! Host-owned development site registrations for one SSH transport.
use super::*;
use rand_core::RngCore;
use std::{net::SocketAddr, num::NonZeroU16, os::unix::fs::PermissionsExt, sync::Arc};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    sync::Mutex,
    task::{JoinHandle, JoinSet},
};
mod caddy;
mod tls;

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Scheme {
    #[default]
    Http,
    Https,
}
impl Scheme {
    fn is_http(&self) -> bool {
        *self == Self::Http
    }
    fn default_port(self) -> u16 {
        if self.is_http() {
            80
        } else {
            443
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub binary: Option<PathBuf>,
    // Older single-listener profiles and recovery journals used scheme/public_port.
    scheme: Option<Scheme>,
    allow_http: Option<bool>,
    allow_https: Option<bool>,
    http_port: Option<NonZeroU16>,
    https_port: Option<NonZeroU16>,
    http_server: Option<String>,
    https_server: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ca_certificate: Option<PathBuf>,
    pub namespace: Option<String>,
    #[serde(default = "admin")]
    pub admin: SocketAddr,
    #[serde(default = "default_server")]
    server: String,
    public_port: Option<NonZeroU16>,
    pub socket_directory: Option<PathBuf>,
}
fn default_server() -> String {
    "enclo".into()
}
fn admin() -> SocketAddr {
    "127.0.0.1:2019".parse().unwrap()
}
fn label(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 63
        && !s.starts_with('-')
        && !s.ends_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}
struct Endpoint<'a> {
    config: &'a Config,
    scheme: Scheme,
    server: String,
    port: u16,
}
impl Endpoint<'_> {
    fn url(&self, host: &str) -> String {
        let scheme = if self.scheme.is_http() {
            "http"
        } else {
            "https"
        };
        if self.port == self.scheme.default_port() {
            format!("{scheme}://{host}")
        } else {
            format!("{scheme}://{host}:{}", self.port)
        }
    }
}
impl Config {
    fn allows(&self, scheme: Scheme) -> bool {
        match scheme {
            Scheme::Http => self
                .allow_http
                .unwrap_or(self.scheme.unwrap_or_default().is_http()),
            Scheme::Https => self
                .allow_https
                .unwrap_or(self.scheme == Some(Scheme::Https)),
        }
    }
    fn endpoint(&self, scheme: Scheme) -> Endpoint<'_> {
        let (server, port) = match scheme {
            Scheme::Http => (
                self.http_server
                    .clone()
                    .unwrap_or_else(|| self.server.clone()),
                self.http_port,
            ),
            Scheme::Https => (
                self.https_server.clone().unwrap_or_else(|| {
                    if self.allows(Scheme::Http) {
                        format!("{}-https", self.server)
                    } else {
                        self.server.clone()
                    }
                }),
                self.https_port,
            ),
        };
        let legacy_port = self
            .public_port
            .filter(|_| scheme == self.scheme.unwrap_or_default());
        Endpoint {
            config: self,
            scheme,
            server,
            port: port
                .or(legacy_port)
                .map(NonZeroU16::get)
                .unwrap_or_else(|| scheme.default_port()),
        }
    }
    fn endpoints(&self) -> impl Iterator<Item = Endpoint<'_>> {
        [Scheme::Http, Scheme::Https]
            .into_iter()
            .filter(|s| self.allows(*s))
            .map(|s| self.endpoint(s))
    }
    fn select(&self, requested: Vec<Scheme>, require_https: bool) -> Result<Vec<Scheme>> {
        ensure!(
            !require_https || requested.is_empty(),
            "use either --scheme or --require-https"
        );
        let mut selected = Vec::new();
        for scheme in requested {
            ensure!(
                self.allows(scheme),
                "{scheme:?} previews are disabled on this connection"
            );
            if !selected.contains(&scheme) {
                selected.push(scheme);
            }
        }
        if selected.is_empty() {
            ensure!(
                !require_https || self.allows(Scheme::Https),
                "HTTPS is required but disabled on this connection"
            );
            selected.push(if self.allows(Scheme::Https) {
                Scheme::Https
            } else {
                Scheme::Http
            });
        }
        Ok(selected)
    }
    pub(super) fn validate(&self) -> Result<()> {
        ensure!(
            self.admin.ip().is_loopback(),
            "Caddy admin must use a loopback address"
        );
        ensure!(
            self.scheme.is_none() || (self.allow_http.is_none() && self.allow_https.is_none()),
            "use allow_http/allow_https instead of combining them with legacy scheme"
        );
        ensure!(
            self.endpoints().next().is_some(),
            "web publishing requires HTTP or HTTPS"
        );
        for endpoint in self.endpoints() {
            ensure!(
                !endpoint.server.is_empty()
                    && endpoint
                        .server
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c)),
                "invalid Caddy server name"
            );
        }
        if self.allows(Scheme::Http) && self.allows(Scheme::Https) {
            let http = self.endpoint(Scheme::Http);
            let https = self.endpoint(Scheme::Https);
            ensure!(
                http.port != https.port && http.server != https.server,
                "HTTP and HTTPS require distinct Caddy servers and ports"
            );
        }
        if let Some(ns) = &self.namespace {
            validate_namespace(ns)?;
        }
        if let Some(dir) = &self.socket_directory {
            let meta = fs::symlink_metadata(dir)?;
            ensure!(
                dir.is_absolute()
                    && meta.is_dir()
                    && meta.uid() == unsafe { libc::geteuid() }
                    && meta.mode() & 0o022 == 0,
                "web socket_directory must be absolute, owned by you and writable only by you"
            );
        }
        Ok(())
    }
}
fn validate_namespace(ns: &str) -> Result<()> {
    ensure!(
        ns.len() <= 178 && ns.split('.').all(label),
        "invalid web namespace; set services.web.namespace to a DNS label"
    );
    Ok(())
}
#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
enum Request {
    Publish {
        name: String,
        port: NonZeroU16,
        #[serde(default)]
        require_https: bool,
        #[serde(default)]
        schemes: Vec<Scheme>,
    },
    Serve {
        name: String,
        port: NonZeroU16,
        #[serde(default)]
        require_https: bool,
        #[serde(default)]
        schemes: Vec<Scheme>,
    },
    List,
    Unpublish {
        name: String,
    },
}
pub(super) type PersistentSites = BTreeMap<String, (u16, Vec<Scheme>)>;
struct Site {
    schemes: Vec<Scheme>,
    port: u16,
    socket: PathBuf,
    lease: Option<u64>,
}
// Keep the previous adapter and master identity until route withdrawal succeeds.
// Both supervisor locks are held before this journal is read on a new startup.
#[derive(Serialize, Deserialize)]
struct Generation {
    config: Config,
    master_pid: u32,
    master_inode: u64,
    master_device: u64,
}
pub(super) const JOURNAL: &str = "web-generation.json";
fn owner(runtime: &Runtime) -> Result<String> {
    Ok(format!(
        "enclo-{:x}-",
        Sha256::digest(runtime.dir.canonicalize()?.as_os_str().as_encoded_bytes())
    ))
}
fn upstream_prefix(owner: &str) -> String {
    format!("web-{}-", &owner[6..18])
}

const PENDING_PREFIX: &str = "web-pending-";
fn pending_name(config: &Config) -> Result<String> {
    let digest = format!("{:x}", Sha256::digest(serde_json::to_vec(config)?));
    Ok(format!("{PENDING_PREFIX}{}.json", &digest[..16]))
}

/// Withdraws routes and SSH state left by earlier web generations. Failures are
/// logged, never fatal: services that don't need Caddy, including profiles that
/// no longer publish web previews, must still start while Caddy is unreachable.
/// A journal whose routes could not be withdrawn is kept and retried on a later
/// start; its sockets are already gone, so stale routes can only fail requests.
pub(super) async fn recover(runtime: &Runtime, profile: &ConnectionProfile) {
    if let Err(error) = recover_journals(runtime, profile).await {
        tracing::warn!(
            error = format!("{error:#}"),
            "could not recover previous web generation; will retry on next start"
        );
    }
}
async fn recover_journals(runtime: &Runtime, profile: &ConnectionProfile) -> Result<()> {
    use std::io::ErrorKind;
    let owner = owner(runtime)?;
    let journal = runtime.dir.join(JOURNAL);
    match fs::read(&journal) {
        Ok(bytes) => match serde_json::from_slice::<Generation>(&bytes) {
            Ok(old) => {
                if let Err(error) = retire_master(runtime, profile, &old).await {
                    tracing::warn!(
                        error = format!("{error:#}"),
                        "could not retire previous web SSH master"
                    );
                }
                if let Err(error) = remove_upstreams(runtime, &old.config, &owner) {
                    tracing::warn!(
                        error = format!("{error:#}"),
                        "could not remove previous web sockets"
                    );
                }
                if withdraw(&old.config, &owner).await {
                    fs::remove_file(&journal)?;
                } else {
                    // Out of the way of the journal the next generation writes.
                    fs::rename(&journal, runtime.dir.join(pending_name(&old.config)?))?;
                }
            }
            Err(error) => tracing::warn!(
                %error,
                journal = %journal.display(),
                "unreadable web recovery journal; withdraw its Caddy routes manually"
            ),
        },
        Err(e) if e.kind() == ErrorKind::NotFound => (),
        Err(e) => return Err(e).context("read previous web generation"),
    }
    for entry in fs::read_dir(&runtime.dir)? {
        let path = entry?.path();
        let pending = path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with(PENDING_PREFIX) && n.ends_with(".json"));
        if !pending {
            continue;
        }
        match fs::read(&path)
            .map_err(anyhow::Error::from)
            .and_then(|b| Ok(serde_json::from_slice::<Generation>(&b)?))
        {
            Ok(old) => {
                if withdraw(&old.config, &owner).await {
                    fs::remove_file(&path)?;
                }
            }
            Err(error) => tracing::warn!(
                error = format!("{error:#}"),
                journal = %path.display(),
                "unreadable pending web journal"
            ),
        }
    }
    Ok(())
}
/// Removes every route this runtime owns from the generation's Caddy servers.
async fn withdraw(config: &Config, owner: &str) -> bool {
    let mut withdrawn = true;
    for endpoint in config.endpoints() {
        if let Err(error) = endpoint.reconcile(owner, &BTreeMap::new()).await {
            tracing::warn!(
                error = format!("{error:#}"),
                admin = %config.admin,
                "could not withdraw previous web routes from Caddy; will retry on next start"
            );
            withdrawn = false;
        }
    }
    withdrawn
}
/// Exits the previous generation's master if it is still the one recorded.
/// Any other live master is retired by the services' orphan cleanup.
async fn retire_master(
    runtime: &Runtime,
    profile: &ConnectionProfile,
    old: &Generation,
) -> Result<()> {
    use std::os::unix::fs::FileTypeExt;
    let Ok(meta) = fs::symlink_metadata(runtime.socket()) else {
        return Ok(());
    };
    if !(meta.file_type().is_socket()
        && meta.dev() == old.master_device
        && meta.ino() == old.master_inode
        && runtime.transport_check(profile).await.is_ok())
    {
        return Ok(());
    }
    let check = tokio::time::timeout(
        Duration::from_secs(3),
        runtime
            .control_command("check")
            .arg(&profile.target.ssh)
            .output(),
    )
    .await??;
    let expected = format!("(pid={})", old.master_pid);
    if !(check.status.success()
        && String::from_utf8_lossy(&check.stderr)
            .split_whitespace()
            .any(|token| token == expected))
    {
        return Ok(());
    }
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        runtime
            .control_command("exit")
            .arg(&profile.target.ssh)
            .output(),
    )
    .await??;
    ensure!(
        result.status.success(),
        "could not retire previous web SSH master"
    );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while runtime.transport_check(profile).await.is_ok() {
        ensure!(
            tokio::time::Instant::now() < deadline,
            "previous web SSH master did not exit"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    Ok(())
}
fn remove_upstreams(runtime: &Runtime, config: &Config, owner: &str) -> Result<()> {
    use std::os::unix::fs::FileTypeExt;
    let dir = config.socket_directory.as_ref().unwrap_or(&runtime.dir);
    let prefix = upstream_prefix(owner);
    if dir.is_dir() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name();
            if name
                .to_str()
                .is_some_and(|s| s.starts_with(&prefix) && s.ends_with(".sock"))
                && entry.file_type()?.is_socket()
            {
                fs::remove_file(entry.path())?;
            }
        }
    }
    Ok(())
}
struct Registry {
    config: Config,
    runtime: Runtime,
    target: String,
    namespace: String,
    owner: String,
    sites: BTreeMap<String, Site>,
    closed: bool,
}
impl Registry {
    async fn sync(&self) -> Result<()> {
        for endpoint in self.config.endpoints() {
            let sites = self
                .sites
                .iter()
                .filter(|(_, s)| s.schemes.contains(&endpoint.scheme))
                .map(|(name, site)| (self.hostname(name), site.socket.as_path()))
                .collect();
            endpoint.reconcile(&self.owner, &sites).await?;
        }
        Ok(())
    }
    fn hostname(&self, name: &str) -> String {
        format!("{name}.{}.localhost", self.namespace)
    }
    async fn forward(&self, operation: &str, site: &Site) -> Result<()> {
        let spec = format!("{}:localhost:{}", site.socket.display(), site.port);
        let out = tokio::time::timeout(
            Duration::from_secs(5),
            self.runtime
                .control_command(operation)
                .arg("-L")
                .arg(spec)
                .arg(&self.target)
                .output(),
        )
        .await??;
        ensure!(
            out.status.success(),
            "SSH {operation} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(())
    }
    async fn cancel(&self, site: Site) {
        if let Err(error) = self.forward("cancel", &site).await {
            tracing::warn!(%error,"cancel web forward");
        }
        let _ = fs::remove_file(site.socket);
    }
    async fn add(
        &mut self,
        name: &str,
        port: u16,
        lease: Option<u64>,
        schemes: &[Scheme],
    ) -> Result<()> {
        ensure!(
            name.split('.').all(label),
            "site name must contain lowercase DNS labels separated by dots"
        );
        ensure!(
            self.hostname(name).len() <= 253,
            "published hostname must be at most 253 characters"
        );
        let previous = if let Some(site) = self.sites.get_mut(name) {
            ensure!(
                lease.is_none() && site.lease.is_none() && site.port == port,
                "site name already registered"
            );
            let previous = site.schemes.clone();
            for scheme in schemes {
                if !site.schemes.contains(scheme) {
                    site.schemes.push(*scheme);
                }
            }
            Some(previous)
        } else {
            let directory = self
                .config
                .socket_directory
                .as_ref()
                .unwrap_or(&self.runtime.dir);
            let socket = directory.join(format!(
                "{}{:016x}.sock",
                upstream_prefix(&self.owner),
                rand_core::OsRng.next_u64()
            ));
            ensure!(
                socket.as_os_str().as_encoded_bytes().len() < 104
                    && !socket.to_string_lossy().contains(':'),
                "unusable SSH stream-local socket path"
            );
            let site = Site {
                schemes: schemes.to_vec(),
                port,
                socket,
                lease,
            };
            self.forward("forward", &site).await?;
            let access = fs::set_permissions(&site.socket, fs::Permissions::from_mode(0o660));
            if let Err(error) = access {
                self.cancel(site).await;
                return Err(error.into());
            }
            self.sites.insert(name.to_owned(), site);
            None
        };
        let publication = async {
            self.sync().await?;
            if schemes.contains(&Scheme::Https) {
                self.config
                    .endpoint(Scheme::Https)
                    .verify_preview(&self.hostname(name))
                    .await?;
            }
            Ok::<_, anyhow::Error>(())
        }
        .await;
        if let Err(error) = publication {
            if let Some(original) = previous {
                self.sites.get_mut(name).unwrap().schemes = original;
            } else {
                let failed = self.sites.remove(name).unwrap();
                self.cancel(failed).await;
            }
            self.sync()
                .await
                .with_context(|| format!("failed to roll back publication after {error:#}"))?;
            return Err(error);
        }
        Ok(())
    }
    async fn remove(&mut self, name: &str) -> Result<()> {
        let site = self.sites.remove(name).context("unknown site")?;
        self.cancel(site).await;
        self.sync().await
    }
    async fn handle(&mut self, req: Request) -> Result<(String, Option<(String, u64)>)> {
        ensure!(!self.closed, "web services stopped");
        let leased = matches!(&req, Request::Serve { .. });
        match req {
            Request::List => {
                let mut rows = Vec::new();
                for (name, site) in &self.sites {
                    let lifetime = if site.lease.is_some() {
                        "leased"
                    } else {
                        "persistent"
                    };
                    for scheme in &site.schemes {
                        let url = self.config.endpoint(*scheme).url(&self.hostname(name));
                        rows.push(format!("{name}\t{}\t{lifetime}\t{url}", site.port));
                    }
                }
                Ok((rows.join("\n"), None))
            }
            Request::Publish {
                name,
                port,
                require_https,
                schemes,
            }
            | Request::Serve {
                name,
                port,
                require_https,
                schemes,
            } => {
                let schemes = self.config.select(schemes, require_https)?;
                let lease = leased.then(|| rand_core::OsRng.next_u64());
                self.add(&name, port.get(), lease, &schemes).await?;
                let urls = schemes
                    .iter()
                    .map(|s| self.config.endpoint(*s).url(&self.hostname(&name)))
                    .collect::<Vec<_>>()
                    .join("\n");
                Ok((urls, lease.map(|id| (name, id))))
            }
            Request::Unpublish { name } => {
                ensure!(
                    self.sites
                        .get(&name)
                        .context("unknown site")?
                        .lease
                        .is_none(),
                    "stop the lease owner to withdraw this site"
                );
                self.remove(&name).await?;
                Ok((String::new(), None))
            }
        }
    }
}
async fn client(reg: Arc<Mutex<Registry>>, stream: UnixStream) -> Result<()> {
    let mut stream = BufReader::new(stream);
    let mut bytes = Vec::new();
    tokio::time::timeout(
        Duration::from_secs(5),
        (&mut stream).take(2048).read_until(b'\n', &mut bytes),
    )
    .await??;
    ensure!(bytes.last() == Some(&b'\n'), "incomplete web request");
    let result = reg
        .lock()
        .await
        .handle(serde_json::from_slice(&bytes)?)
        .await;
    let (reply, lease) = match result {
        Ok((output, lease)) => (serde_json::json!({"output":output}), lease),
        Err(error) => (serde_json::json!({"error":format!("{error:#}")}), None),
    };
    let written = stream
        .get_mut()
        .write_all(format!("{reply}\n").as_bytes())
        .await;
    if let Some((name, id)) = lease {
        if written.is_ok() {
            let _ = stream.read_u8().await;
        }
        let mut reg = reg.lock().await;
        if reg.sites.get(&name).is_some_and(|s| s.lease == Some(id)) {
            reg.remove(&name).await?;
        }
    }
    written?;
    Ok(())
}
pub(super) struct Service {
    reg: Arc<Mutex<Registry>>,
    task: JoinHandle<()>,
}
impl Drop for Service {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Service {
    pub(super) async fn start(
        config: &Config,
        runtime: &Runtime,
        target: &str,
        master_pid: u32,
        persistent: &PersistentSites,
    ) -> Result<Self> {
        let default = runtime
            .dir
            .file_name()
            .unwrap()
            .to_string_lossy()
            .to_ascii_lowercase()
            .replace('_', "-");
        let namespace = config.namespace.clone().unwrap_or(default);
        validate_namespace(&namespace)?;
        let owner = owner(runtime)?;
        let master = fs::symlink_metadata(runtime.socket())?;
        let generation = Generation {
            config: config.clone(),
            master_pid,
            master_inode: master.ino(),
            master_device: master.dev(),
        };
        let staging = runtime.dir.join("web-generation.new");
        if staging.exists() {
            fs::remove_file(&staging)?;
        }
        host_services::private_write(&staging, &serde_json::to_vec(&generation)?)?;
        fs::rename(staging, runtime.dir.join(JOURNAL))?;
        let registry = Registry {
            config: config.clone(),
            runtime: runtime.clone(),
            target: target.into(),
            namespace,
            owner,
            sites: BTreeMap::new(),
            closed: false,
        };
        registry.sync().await?;
        let path = runtime.dir.join("web-control");
        if path.exists() {
            fs::remove_file(&path)?;
        }
        let listener = UnixListener::bind(path)?;
        let reg = Arc::new(Mutex::new(registry));
        let shared = reg.clone();
        let task = tokio::spawn(async move {
            let mut clients = JoinSet::new();
            let mut tick = tokio::time::interval(Duration::from_secs(15));
            tick.tick().await;
            loop {
                tokio::select! {
                    accepted = listener.accept(), if clients.len() < 128 => {
                        match accepted {
                            Ok((stream, _)) => { clients.spawn(client(shared.clone(), stream)); }
                            Err(error) => {
                                tracing::warn!(%error, "accept web registration");
                                tokio::time::sleep(Duration::from_millis(100)).await;
                            }
                        }
                    }
                    Some(result) = clients.join_next() => {
                        if let Ok(Err(error)) = result {
                            tracing::debug!(%error, "web registration ended");
                        }
                    }
                    _ = tick.tick() => {
                        let registry = shared.lock().await;
                        if let Err(error) = registry.sync().await {
                            tracing::warn!(%error, "reconcile Caddy web routes");
                        }
                    }
                }
            }
        });
        let service = Self { reg, task };
        // Restoring after reload or transport loss is best effort: a site whose
        // port, hostname or HTTPS preview no longer works drops only that site.
        for (name, (port, schemes)) in persistent {
            let mut reg = service.reg.lock().await;
            let schemes: Vec<Scheme> = schemes
                .iter()
                .copied()
                .filter(|s| reg.config.allows(*s))
                .collect();
            if schemes.is_empty() {
                tracing::warn!(site = %name, "previous site schemes are disabled; dropping it");
                continue;
            }
            if let Err(error) = reg.add(name, *port, None, &schemes).await {
                tracing::warn!(
                    site = %name,
                    port,
                    error = format!("{error:#}"),
                    "could not restore web site; dropping it"
                );
            }
        }
        Ok(service)
    }
    pub(super) async fn stop(self) -> (PersistentSites, bool) {
        let mut reg = self.reg.lock().await;
        reg.closed = true;
        self.task.abort();
        let mut persistent = BTreeMap::new();
        for (name, site) in std::mem::take(&mut reg.sites) {
            if site.lease.is_none() {
                persistent.insert(name, (site.port, site.schemes.clone()));
            }
            reg.cancel(site).await;
        }
        let withdrawn = match reg.sync().await {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!(%error, "Caddy unavailable during withdrawal; next startup will reconcile");
                false
            }
        };
        let _ = fs::remove_file(reg.runtime.dir.join("web-control"));
        (persistent, withdrawn)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn unreachable_caddy_keeps_the_journal_without_failing_startup() {
        let root = tempfile::tempdir().unwrap();
        let runtime = Runtime {
            dir: root.path().join("work"),
        };
        fs::create_dir(&runtime.dir).unwrap();
        // A closed loopback port: Caddy is not running.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let config: Config = toml::from_str(&format!("admin='127.0.0.1:{port}'")).unwrap();
        let generation = Generation {
            config: config.clone(),
            master_pid: 1,
            master_inode: 0,
            master_device: 0,
        };
        fs::write(
            runtime.dir.join(JOURNAL),
            serde_json::to_vec(&generation).unwrap(),
        )
        .unwrap();
        let profile: ConnectionProfile = toml::from_str("[target]\nssh='example'").unwrap();
        recover(&runtime, &profile).await;
        let pending = runtime.dir.join(pending_name(&config).unwrap());
        assert!(!runtime.dir.join(JOURNAL).exists());
        assert!(pending.is_file());
        // Still unreachable: kept for the next start.
        recover(&runtime, &profile).await;
        assert!(pending.is_file());
        // An unreadable journal is reported and left in place, never fatal.
        fs::write(runtime.dir.join(JOURNAL), b"not json").unwrap();
        recover(&runtime, &profile).await;
        assert!(runtime.dir.join(JOURNAL).is_file());
    }
    #[test]
    fn scheme_policy_and_request_order() {
        use Scheme::{Http, Https};
        for (settings, default, http, https) in [
            ("", Http, true, false),
            ("allow_https=true", Https, true, true),
            ("allow_http=false\nallow_https=true", Https, false, true),
            ("scheme='https'", Https, false, true),
        ] {
            let config: Config = toml::from_str(settings).unwrap();
            config.validate().unwrap();
            assert_eq!(config.select(vec![], false).unwrap(), [default]);
            assert_eq!(config.select(vec![Http], false).is_ok(), http);
            assert_eq!(config.select(vec![], true).is_ok(), https);
            assert_eq!(
                config.select(vec![Https, Http], false).is_ok(),
                http && https
            );
        }
        let both: Config = toml::from_str("allow_https=true").unwrap();
        assert_eq!(
            both.select(vec![Https, Http, Https], false).unwrap(),
            [Https, Http]
        );
        for invalid in [
            "allow_http=false",
            "allow_https=true\nhttp_port=443",
            "allow_https=true\nhttps_server='enclo'",
        ] {
            assert!(toml::from_str::<Config>(invalid)
                .unwrap()
                .validate()
                .is_err());
        }
    }
    #[test]
    fn canonical_preview_urls() {
        for (settings, expected) in [
            ("", "http://app.localhost"),
            ("scheme='https'", "https://app.localhost"),
            ("scheme='https'\npublic_port=80", "https://app.localhost:80"),
            ("scheme='http'\npublic_port=443", "http://app.localhost:443"),
            ("scheme='https'\npublic_port=443", "https://app.localhost"),
        ] {
            let config: Config = toml::from_str(&format!("server='test'\n{settings}")).unwrap();
            assert_eq!(
                config
                    .endpoint(config.select(vec![], false).unwrap()[0])
                    .url("app.localhost"),
                expected
            );
        }
    }
}
