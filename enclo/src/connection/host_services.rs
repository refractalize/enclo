//! Host credential service and per-connection SSH preparation. No Podman APIs.
use super::*;
use rand_core::RngCore;
use std::{net::TcpListener, os::unix::fs::DirBuilderExt};
use tokio::io::AsyncWriteExt;

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceConfig {
    pub secrets: Option<SecretsConfig>,
    /// The target client: the installed build for this machine's architecture,
    /// resolved when the profile is loaded, never read from the profile.
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub client: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub web: Option<web::Config>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tunnel: Option<tunnel::Config>,
    #[serde(default)]
    pub agent_skills: AgentSkillsConfig,
    #[serde(default, skip_serializing_if = "ShimsConfig::is_empty")]
    pub shims: ShimsConfig,
}
/// Programs run through the connection's proxy when called by name on the
/// target, via `~/.local/bin/NAME` links to the client's `enclo-proxy-shim`.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ShimsConfig {
    #[serde(default)]
    pub programs: Vec<String>,
}
impl ShimsConfig {
    fn is_empty(&self) -> bool {
        self.programs.is_empty()
    }
    pub fn validate(&self) -> Result<()> {
        for name in &self.programs {
            ensure!(
                name.len() <= 64
                    && name.bytes().next().is_some_and(|b| b.is_ascii_alphanumeric())
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
                    && name != "enclo"
                    && !name.starts_with("enclo-"),
                "invalid services.shims program {name:?}: use a plain command name other than enclo"
            );
        }
        Ok(())
    }
}
impl ServiceConfig {
    pub fn tunnels_enabled(&self) -> bool {
        self.tunnel.as_ref().is_some_and(|t| t.enabled)
    }
    pub fn target_helpers(&self) -> impl Iterator<Item = (&'static str, PathBuf)> + '_ {
        let client = self.client();
        [
            (
                "enclo-web",
                self.web.is_some(),
                self.web.as_ref().and_then(|web| web.binary.as_ref()),
            ),
            ("enclo-tunnel", self.tunnels_enabled(), None),
        ]
        .into_iter()
        .filter(|(_, enabled, _)| *enabled)
        .filter_map(move |(name, _, configured)| {
            let path = configured
                .cloned()
                .or_else(|| client.map(|p| p.with_file_name(name)))?;
            Some((name, path))
        })
    }
    pub fn client(&self) -> Option<&PathBuf> {
        self.client.as_ref()
    }
}
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AgentSkillsConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_agents")]
    pub agents: Vec<SkillAgent>,
}
impl Default for AgentSkillsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            agents: default_agents(),
        }
    }
}
fn default_agents() -> Vec<SkillAgent> {
    vec![SkillAgent::Agents, SkillAgent::Claude]
}
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillAgent {
    Agents,
    Claude,
    Cline,
}
impl AgentSkillsConfig {
    fn directories(&self) -> Vec<&'static str> {
        if !self.enabled {
            return Vec::new();
        }
        self.agents
            .iter()
            .map(|agent| match agent {
                SkillAgent::Claude => ".claude/skills",
                SkillAgent::Cline => ".cline/skills",
                SkillAgent::Agents => ".agents/skills",
            })
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect()
    }
}

#[cfg(test)]
mod skill_tests {
    use super::*;

    #[test]
    fn destinations_default_to_shared_agents_and_claude_and_are_deduplicated() {
        assert!(AgentSkillsConfig::default().directories().is_empty());
        let enabled: AgentSkillsConfig = toml::from_str("enabled = true").unwrap();
        assert_eq!(enabled.directories(), [".agents/skills", ".claude/skills"]);
        let selected: AgentSkillsConfig =
            toml::from_str("enabled = true\nagents = ['agents', 'cline', 'agents']").unwrap();
        assert_eq!(selected.directories(), [".agents/skills", ".cline/skills"]);
    }
}
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SecretsConfig {
    /// Existing, trusted host secrets policy. Relative to the connection profile.
    pub config: PathBuf,
    #[serde(default = "default_port")]
    pub remote_proxy_port: u16,
    #[serde(default)]
    pub proxy_mode: ProxyMode,
}
fn default_port() -> u16 {
    18080
}
#[derive(Debug, Default, Clone, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProxyMode {
    #[default]
    Explicit,
    Implicit,
}

#[derive(Clone)]
pub struct Prepared {
    config: SecretsConfig,
    source_dir: PathBuf,
    snapshot: String,
    binary: PathBuf,
    socket_enabled: bool,
    proxy_enabled: bool,
    ca: Option<Vec<u8>>,
}
impl Prepared {
    pub async fn load(profile: &ConnectionProfile, runtime: &Path) -> Result<Option<Self>> {
        let Some(config) = &profile.services.secrets else {
            return Ok(None);
        };
        let mut parsed: toml::Value = toml::from_str(&fs::read_to_string(&config.config)?)?;
        let source_dir = config.config.parent().unwrap().to_owned();
        let proxy_enabled = parsed
            .get("proxy")
            .and_then(|p| p.get("enabled"))
            .and_then(toml::Value::as_bool)
            .unwrap_or(false);
        let socket_enabled = parsed
            .get("secrets")
            .and_then(|s| s.get("socket"))
            .and_then(|s| s.get("enabled"))
            .and_then(toml::Value::as_bool)
            .unwrap_or(true);
        let mut ca = None;
        if proxy_enabled {
            if let Some(tls) = parsed.get_mut("proxy").and_then(|p| p.get_mut("tls")) {
                for field in ["ca_cert", "ca_key"] {
                    let value = tls
                        .get(field)
                        .and_then(toml::Value::as_str)
                        .context("proxy TLS paths are required")?;
                    let mut path = PathBuf::from(value);
                    if path.is_relative() {
                        path = source_dir.join(path);
                    }
                    path = path.canonicalize()?;
                    if field == "ca_cert" && proxy_enabled {
                        ca = Some(fs::read(&path)?);
                    }
                    tls[field] = toml::Value::String(
                        path.to_str().context("TLS path must be UTF-8")?.into(),
                    );
                }
            }
        }
        let prepared = Self {
            config: config.clone(),
            source_dir,
            snapshot: toml::to_string(&parsed)?,
            binary: crate::install_layout::host_helper("enclo-secrets")?,
            socket_enabled,
            proxy_enabled,
            ca,
        };
        let check = runtime.join(format!("check-{:x}.toml", rand_core::OsRng.next_u64()));
        private_write(&check, prepared.snapshot.as_bytes())?;
        let result = checked(
            Command::new(&prepared.binary)
                .args(["check", "--config"])
                .arg(&check)
                .args(["--listen", "127.0.0.1:1"]),
        )
        .await;
        let _ = fs::remove_file(check);
        result.context("validate secrets policy before changing services")?;
        Ok(Some(prepared))
    }
}

#[derive(Serialize)]
pub struct Status {
    pub running: bool,
    pub pid: Option<u32>,
    pub socket_enabled: bool,
    pub proxy_enabled: bool,
    pub host_proxy: Option<String>,
    pub remote_directory: Option<String>,
    pub remote_proxy_port: Option<u16>,
    pub policy_revision: String,
}

pub struct HostServices {
    prepared: Option<Prepared>,
    dir: PathBuf,
    child: Option<Child>,
    group: Option<i32>,
    remote: Option<String>,
    proxy_addr: Option<String>,
    password: Option<String>,
    connection_name: String,
    settings: BTreeMap<String, String>,
}
impl Drop for HostServices {
    fn drop(&mut self) {
        // Also terminate credential backends if startup is cancelled.
        if let Some(group) = self.group.take() {
            unsafe {
                libc::kill(-group, libc::SIGKILL);
            }
        }
    }
}
impl HostServices {
    pub fn new(prepared: Option<Prepared>, root: &Path) -> Result<Self> {
        let dir = root
            .canonicalize()?
            .join(format!("hs-{:08x}", rand_core::OsRng.next_u32()));
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
        Ok(Self {
            prepared,
            dir,
            child: None,
            group: None,
            remote: None,
            proxy_addr: None,
            password: None,
            connection_name: root
                .file_name()
                .and_then(|s| s.to_str())
                .context("invalid connection name")?
                .to_owned(),
            settings: BTreeMap::new(),
        })
    }
    pub fn status(&self) -> Option<Status> {
        let prepared = self.prepared.as_ref()?;
        Some(Status {
            running: self.child.as_ref().and_then(Child::id).is_some(),
            pid: self.child.as_ref().and_then(Child::id),
            socket_enabled: prepared.socket_enabled,
            proxy_enabled: prepared.proxy_enabled,
            host_proxy: self.proxy_addr.clone(),
            remote_directory: self.remote.clone(),
            remote_proxy_port: prepared
                .proxy_enabled
                .then_some(prepared.config.remote_proxy_port),
            policy_revision: format!("{:x}", Sha256::digest(prepared.snapshot.as_bytes())),
        })
    }
    pub fn exited(&mut self) -> Result<bool> {
        Ok(match &mut self.child {
            Some(child) => child.try_wait()?.is_some(),
            None => self.prepared.is_some(),
        })
    }
    pub async fn start(&mut self) -> Result<()> {
        let Some(prepared) = self.prepared.as_ref() else {
            return Ok(());
        };
        let policy = self.dir.join("config.toml");
        private_write(&policy, prepared.snapshot.as_bytes())?;
        let mut cmd = Command::new(&prepared.binary);
        cmd.args(["serve", "--config"])
            .arg(policy)
            .arg("--socket")
            .arg(self.dir.join("sock"))
            .arg("--ready-file")
            .arg(self.dir.join("ready"))
            .current_dir(&prepared.source_dir)
            .process_group(0)
            .kill_on_drop(true)
            .stdin(Stdio::null());
        let listener = if prepared.proxy_enabled {
            let password = format!(
                "{:016x}{:016x}",
                rand_core::OsRng.next_u64(),
                rand_core::OsRng.next_u64()
            );
            let output = checked(
                Command::new(&prepared.binary)
                    .args(["generate-basic-auth", "enclo"])
                    .env("ENCLO_PROXY_PASSWORD", &password),
            )
            .await?;
            let auth: toml::Value = toml::from_str(std::str::from_utf8(&output)?)?;
            let hash = auth["proxy"]["auth"]["password_hash"]
                .as_str()
                .context("missing generated proxy password hash")?;
            cmd.args(["--username", "enclo", "--password-hash", hash]);
            self.password = Some(password);
            let listener = TcpListener::bind("127.0.0.1:0")?;
            self.proxy_addr = Some(listener.local_addr()?.to_string());
            let fd = listener.as_raw_fd();
            cmd.arg("--listen-fd").arg(fd.to_string());
            unsafe {
                cmd.pre_exec(move || {
                    if libc::fcntl(fd, libc::F_SETFD, 0) == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            Some(listener)
        } else {
            None
        };
        let log_target = enclo_logging::Target::from_env()?;
        let log = log_target.open(&self.dir.parent().unwrap().join("host-services.log"))?;
        cmd.env("ENCLO_LOG_TARGET", log_target.as_str());
        cmd.stdout(log.try_clone()?).stderr(log);
        let child = cmd.spawn()?;
        self.group = child.id().map(|id| id as i32);
        self.child = Some(child);
        drop(listener);
        let socket_enabled = prepared.socket_enabled;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        loop {
            ensure!(
                !self.exited()?,
                "host secrets service exited; inspect service diagnostics"
            );
            if self.dir.join("ready").exists()
                && (!socket_enabled
                    || tokio::net::UnixStream::connect(self.dir.join("sock"))
                        .await
                        .is_ok())
            {
                break;
            }
            ensure!(
                tokio::time::Instant::now() < deadline,
                "host secrets readiness timed out; inspect service diagnostics"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Ok(())
    }
    pub async fn prepare_remote(&mut self, profile: &ConnectionProfile) -> Result<Vec<Forward>> {
        let bytes = remote(
            profile,
            "umask 077; mktemp -d /tmp/enclo-svc.XXXXXXXXXX",
            &[],
        )
        .await?;
        let dir = String::from_utf8(bytes)?.trim().to_owned();
        ensure!(
            dir.starts_with("/tmp/enclo-svc.")
                && dir.len() <= 64
                && dir[5..]
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)),
            "invalid remote services directory"
        );
        self.remote = Some(dir.clone());
        let mut forwards = Vec::new();
        let mut settings = BTreeMap::new();
        for (service, key, enabled) in [
            ("web", "ENCLO_WEB_SOCKET", profile.services.web.is_some()),
            (
                "tunnel",
                "ENCLO_TUNNEL_SOCKET",
                profile.services.tunnels_enabled(),
            ),
        ] {
            if !enabled {
                continue;
            }
            let path = format!("{dir}/{service}.sock");
            let local = self
                .dir
                .parent()
                .unwrap()
                .join(format!("{service}-control"));
            forwards.push(Forward {
                direction: Direction::Remote,
                spec: format!("{path}:{}", local.display()),
            });
            settings.insert(key.into(), path);
        }
        if let Some(prepared) = &self.prepared {
            if prepared.socket_enabled {
                forwards.push(Forward {
                    direction: Direction::Remote,
                    spec: format!("{dir}/secrets.sock:{}", self.dir.join("sock").display()),
                });
            }
            settings.insert("ENCLO_SECRETS_SOCKET".into(), format!("{dir}/secrets.sock"));
            if let Some(address) = &self.proxy_addr {
                let port = prepared.config.remote_proxy_port;
                forwards.push(Forward {
                    direction: Direction::Remote,
                    spec: format!("127.0.0.1:{port}:{address}"),
                });
                let proxy = format!(
                    "http://enclo:{}@127.0.0.1:{port}",
                    self.password.as_ref().unwrap()
                );
                settings.insert("ENCLO_PROXY".into(), proxy.clone());
                if matches!(prepared.config.proxy_mode, ProxyMode::Implicit) {
                    for name in ["HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy"] {
                        settings.insert(name.into(), proxy.clone());
                    }
                }
                let ca = prepared
                    .ca
                    .as_ref()
                    .context("proxy CA certificate is required")?;
                remote(
                    profile,
                    &format!("umask 077; cat > {}", quote(&format!("{dir}/ca.pem"))),
                    ca,
                )
                .await?;
                // Retain normal public trust; scope the extra CA to enclo sessions.
                remote(profile, &format!("umask 077; : > '{dir}/ca-bundle.pem'; for f in /etc/ssl/certs/ca-certificates.crt /etc/pki/tls/certs/ca-bundle.crt /etc/ssl/cert.pem; do if [ -r \"$f\" ]; then cat \"$f\" > '{dir}/ca-bundle.pem'; break; fi; done; printf '\\n' >> '{dir}/ca-bundle.pem'; cat '{dir}/ca.pem' >> '{dir}/ca-bundle.pem'"), &[]).await?;
                for name in [
                    "SSL_CERT_FILE",
                    "REQUESTS_CA_BUNDLE",
                    "CURL_CA_BUNDLE",
                    "GIT_SSL_CAINFO",
                    "AWS_CA_BUNDLE",
                ] {
                    settings.insert(name.into(), format!("{dir}/ca-bundle.pem"));
                }
                settings.insert("NODE_EXTRA_CA_CERTS".into(), format!("{dir}/ca.pem"));
            }
        }
        if let Some(binary) = profile.services.client() {
            let bytes = fs::read(binary).context("read target-compatible container client")?;
            remote(profile, &format!("umask 077; mkdir '{dir}/bin' '{dir}/commands' && cat > '{dir}/bin/enclo' && chmod 700 '{dir}/bin/enclo'"), &bytes).await?;
            if profile.services.secrets.is_some() {
                remote(profile, &format!("cd '{dir}/commands' && for cmd in get run proxy auth aws-credentials; do ln ../bin/enclo enclo-$cmd || exit 1; done"), &[]).await?;
            }
            for (name, path) in profile.services.target_helpers() {
                remote(profile, &format!("umask 077; cat > '{dir}/commands/{name}' && chmod 700 '{dir}/commands/{name}' && '{dir}/commands/{name}' --help >/dev/null"), &fs::read(&path).with_context(|| format!("read target helper {}",path.display()))?).await?;
            }
            remote(
                profile,
                &format!("'{dir}/bin/enclo' --help >/dev/null"),
                &[],
            )
            .await
            .context("the installed target client must run on the target; its architecture/libc must match this machine's")?;
        }
        let mut env = String::from("# Private connection environment\n");
        for (name, value) in &settings {
            env.push_str(&format!("export {name}={}\n", quote(value)));
        }
        if profile.services.client().is_some() {
            env.push_str(&format!(
                "export ENCLO_CONNECTION={}\nexport PATH=\"$HOME/.local/bin:$PATH\"\n",
                quote(&self.connection_name)
            ));
        }
        self.settings = settings;
        remote(
            profile,
            &format!("umask 077; cat > '{dir}/env.sh'"),
            env.as_bytes(),
        )
        .await?;
        Ok(forwards)
    }
    pub async fn publish(&self, profile: &ConnectionProfile) -> Result<()> {
        if profile.services.client().is_some() {
            let dir = self
                .remote
                .as_ref()
                .context("remote services not prepared")?;
            let mut settings = serde_json::json!({"generation":dir, "env":self.settings});
            // Preserve the old wire format for clients without skill support.
            // New clients treat an omitted field as withdrawal of this feature.
            if profile.services.agent_skills.enabled {
                settings["skill_directories"] =
                    serde_json::to_value(profile.services.agent_skills.directories())?;
            }
            // Omitted when empty so older clients keep accepting the settings.
            if !profile.services.shims.programs.is_empty() {
                settings["shims"] = serde_json::to_value(&profile.services.shims.programs)?;
            }
            remote(
                profile,
                &format!(
                    "'{dir}/bin/enclo' service-install {}",
                    quote(&self.connection_name)
                ),
                &serde_json::to_vec(&settings)?,
            )
            .await
            .context("install user-local client and publish service settings")?;
        }
        Ok(())
    }
    pub fn environment_file(&self) -> Option<String> {
        self.remote.as_ref().map(|dir| format!("{dir}/env.sh"))
    }
    pub async fn stop(&mut self, profile: &ConnectionProfile) -> Result<()> {
        if let Some(group) = self.group.take() {
            unsafe {
                libc::kill(-group, libc::SIGTERM);
            }
            if let Some(child) = &mut self.child {
                let _ = tokio::time::timeout(Duration::from_secs(3), child.wait()).await;
            }
            unsafe {
                libc::kill(-group, libc::SIGKILL);
            }
            if let Some(child) = &mut self.child {
                let _ = child.wait().await;
            }
        }
        self.child = None;
        self.password = None;
        if let Some(dir) = self.remote.take() {
            if profile.services.client().is_some() {
                if let Err(error) = remote(
                    profile,
                    &format!(
                        "'{dir}/bin/enclo' service-remove {} {}",
                        quote(&self.connection_name),
                        quote(&dir)
                    ),
                    &[],
                )
                .await
                {
                    tracing::warn!(%error, "could not withdraw remote service settings and agent skills");
                }
            }
            // Only remove the private mktemp directory created by this instance.
            let _ = tokio::time::timeout(
                Duration::from_secs(5),
                remote(profile, &format!("rm -rf -- {}", quote(&dir)), &[]),
            )
            .await;
        }
        match fs::remove_dir_all(&self.dir) {
            Ok(()) => (),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
        }
        Ok(())
    }
}

pub(super) fn private_write(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    file.write_all(bytes)?;
    Ok(())
}
async fn checked(cmd: &mut Command) -> Result<Vec<u8>> {
    cmd.kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(30), cmd.output()).await??;
    ensure!(
        output.status.success(),
        "service command failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(output.stdout)
}
async fn remote(profile: &ConnectionProfile, script: &str, input: &[u8]) -> Result<Vec<u8>> {
    let mut cmd = profile.independent();
    cmd.arg("-T")
        .arg(&profile.target.ssh)
        .arg(script)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn()?;
    let result = tokio::time::timeout(Duration::from_secs(30), async {
        child.stdin.take().unwrap().write_all(input).await?;
        let output = child.wait_with_output().await?;
        ensure!(
            output.status.success(),
            "remote service preparation failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(output.stdout)
    })
    .await?;
    result
}
