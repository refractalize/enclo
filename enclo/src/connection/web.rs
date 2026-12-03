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

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub binary: PathBuf,
    pub namespace: Option<String>,
    #[serde(default = "admin")]
    pub admin: SocketAddr,
    pub server: String,
    #[serde(default = "http_port")]
    pub public_port: NonZeroU16,
    pub socket_directory: Option<PathBuf>,
}
fn admin() -> SocketAddr {
    "127.0.0.1:2019".parse().unwrap()
}
fn http_port() -> NonZeroU16 {
    NonZeroU16::new(80).unwrap()
}
fn label(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 63
        && !s.starts_with('-')
        && !s.ends_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}
impl Config {
    pub(super) fn validate(&self) -> Result<()> {
        ensure!(
            self.admin.ip().is_loopback(),
            "Caddy admin must use a loopback address"
        );
        ensure!(
            self.server
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
                && !self.server.is_empty(),
            "invalid Caddy server name"
        );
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
    Publish { name: String, port: NonZeroU16 },
    Serve { name: String, port: NonZeroU16 },
    List,
    Unpublish { name: String },
}
struct Site {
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

pub(super) async fn recover(runtime: &Runtime, profile: &ConnectionProfile) -> Result<()> {
    use std::{io::ErrorKind, os::unix::fs::FileTypeExt};
    let journal = runtime.dir.join(JOURNAL);
    let bytes = match fs::read(&journal) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    let old: Generation = serde_json::from_slice(&bytes).context("read previous web generation")?;
    let owner = owner(runtime)?;
    old.config
        .reconcile(&owner, &BTreeMap::new())
        .await
        .context("withdraw previous web generation from Caddy")?;
    if let Ok(meta) = fs::symlink_metadata(runtime.socket()) {
        if meta.file_type().is_socket()
            && meta.dev() == old.master_device
            && meta.ino() == old.master_inode
            && runtime.transport_check(profile).await.is_ok()
        {
            let check = tokio::time::timeout(
                Duration::from_secs(3),
                runtime
                    .control_command("check")
                    .arg(&profile.target.ssh)
                    .output(),
            )
            .await??;
            let expected = format!("(pid={})", old.master_pid);
            ensure!(
                check.status.success()
                    && String::from_utf8_lossy(&check.stderr)
                        .split_whitespace()
                        .any(|token| token == expected),
                "existing SSH master differs from the previous web generation"
            );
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
        }
    }
    let dir = old.config.socket_directory.as_ref().unwrap_or(&runtime.dir);
    let prefix = upstream_prefix(&owner);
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
    fs::remove_file(journal)?;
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
        let sites = self
            .sites
            .iter()
            .map(|(name, site)| (self.hostname(name), site.socket.as_path()))
            .collect();
        self.config.reconcile(&self.owner, &sites).await
    }
    fn hostname(&self, name: &str) -> String {
        format!("{name}.{}.localhost", self.namespace)
    }
    fn url(&self, name: &str) -> String {
        let host = self.hostname(name);
        match self.config.public_port.get() {
            80 => format!("http://{host}"),
            p => format!("http://{host}:{p}"),
        }
    }
    async fn forward(&self, operation: &str, site: &Site) -> Result<()> {
        let spec = format!("{}:127.0.0.1:{}", site.socket.display(), site.port);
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
    async fn add(&mut self, name: &str, port: u16, lease: Option<u64>) -> Result<()> {
        ensure!(
            name.split('.').all(label),
            "site name must contain lowercase DNS labels separated by dots"
        );
        ensure!(
            self.hostname(name).len() <= 253,
            "published hostname must be at most 253 characters"
        );
        if let Some(old) = self.sites.get(name) {
            ensure!(
                lease.is_none() && old.lease.is_none() && old.port == port,
                "site name already registered"
            );
            return self.sync().await;
        }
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
            port,
            socket,
            lease,
        };
        self.forward("forward", &site).await?;
        let access = fs::set_permissions(&site.socket, fs::Permissions::from_mode(0o660));
        self.sites.insert(name.to_owned(), site);
        let result = async {
            access?;
            self.sync().await
        }
        .await;
        if result.is_err() {
            let failed = self.sites.remove(name).unwrap();
            self.cancel(failed).await;
        }
        result
    }
    async fn remove(&mut self, name: &str) -> Result<()> {
        let site = self.sites.remove(name).context("unknown site")?;
        self.cancel(site).await;
        self.sync().await
    }
    async fn handle(&mut self, req: Request) -> Result<(String, Option<(String, u64)>)> {
        ensure!(!self.closed, "web services stopped");
        match req {
            Request::List => Ok((
                self.sites
                    .iter()
                    .map(|(n, s)| {
                        format!(
                            "{n}\t{}\t{}\t{}",
                            s.port,
                            if s.lease.is_some() {
                                "leased"
                            } else {
                                "persistent"
                            },
                            self.url(n)
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
                None,
            )),
            Request::Publish { name, port } => {
                self.add(&name, port.get(), None).await?;
                Ok((self.url(&name), None))
            }
            Request::Serve { name, port } => {
                let id = rand_core::OsRng.next_u64();
                self.add(&name, port.get(), Some(id)).await?;
                Ok((self.url(&name), Some((name, id))))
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
        persistent: &BTreeMap<String, u16>,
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
        for (name, port) in persistent {
            let result = service.reg.lock().await.add(name, *port, None).await;
            if let Err(error) = result {
                service.stop().await;
                return Err(error);
            }
        }
        Ok(service)
    }
    pub(super) async fn stop(self) -> (BTreeMap<String, u16>, bool) {
        let mut reg = self.reg.lock().await;
        reg.closed = true;
        self.task.abort();
        let mut persistent = BTreeMap::new();
        for (name, site) in std::mem::take(&mut reg.sites) {
            if site.lease.is_none() {
                persistent.insert(name, site.port);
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
