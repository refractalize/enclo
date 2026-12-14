//! Foreground OpenSSH connections, independent of Podman and the installed daemon.
use crate::lifecycle::{Environment, Machine, MachineOwnership, Services, Sessions};
use anyhow::{bail, ensure, Context, Result};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
mod claim;
pub use claim::is_in_use;
pub mod host_services;
pub mod service_restart;
pub mod supervisor;
mod tunnel;
mod web;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawFd,
    },
    path::{Path, PathBuf},
    process::{ExitStatus, Stdio},
    time::Duration,
};
use tokio::process::{Child, Command};

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectionProfile {
    #[serde(skip_deserializing, default, skip_serializing_if = "Option::is_none")]
    pub local_desktop: Option<crate::desktop::Plan>,
    pub target: Target,
    #[serde(default)]
    pub forwards: Vec<Forward>,
    #[serde(default)]
    pub session: SessionConfig,
    #[serde(default)]
    pub services: host_services::ServiceConfig,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    #[serde(default)]
    pub ssh: String,
    pub host: Option<String>,
    /// Optional OpenSSH config; relative paths are relative to the profile.
    pub config: Option<PathBuf>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Forward {
    pub direction: Direction,
    /// OpenSSH forwarding specification, passed as one argument.
    pub spec: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Local,
    Remote,
}

#[derive(Debug, Default, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionConfig {
    pub workdir: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

impl ConnectionProfile {
    pub fn load(path: &Path) -> Result<Self> {
        let mut profile: Self = toml::from_str(&fs::read_to_string(path).with_context(|| {
            format!(
                "read connection profile {}; check --config-dir or ENCLO_CONFIG_DIR",
                path.display()
            )
        })?)?;
        if let Some(config) = &mut profile.target.config {
            if config.is_relative() {
                *config = path.parent().unwrap_or(Path::new(".")).join(&config);
            }
            *config = config.canonicalize().context("resolve SSH config")?;
        }
        let services = &mut profile.services;
        let secrets_files = services.secrets.iter_mut().map(|s| &mut s.config);
        let web_files = services
            .web
            .iter_mut()
            .flat_map(|web| web.binary.iter_mut().chain(web.ca_certificate.iter_mut()));
        for file in secrets_files.chain(web_files) {
            if file.is_relative() {
                *file = path.parent().unwrap_or(Path::new(".")).join(&*file);
            }
            *file = file
                .canonicalize()
                .with_context(|| format!("resolve connection service file {}", file.display()))?;
        }
        // Services that run the target client use the installed build for this
        // machine's architecture. Startup selects another installed build when
        // the target's architecture differs.
        let services = &profile.services;
        if services.secrets.is_some()
            || services.web.is_some()
            || services.tunnels_enabled()
            || services.agent_skills.enabled
            || !services.shims.programs.is_empty()
        {
            profile.services.client = crate::install_layout::bundled_client();
        }
        profile.validate()?;
        Ok(profile)
    }

    fn validate(&self) -> Result<()> {
        for (name, path) in self.services.target_helpers() {
            ensure!(path.is_file(), "missing {name} at {}", path.display());
        }
        if let Some(tunnel) = &self.services.tunnel {
            tunnel.validate()?;
        }
        if self.services.tunnels_enabled() {
            ensure!(
                self.services.client().is_some(),
                "tunnels require an installed target build of enclo-container-client for this architecture"
            );
        }
        if let Some(web) = &self.services.web {
            web.validate()?;
            ensure!(
                self.services.client().is_some(),
                "web publishing requires an installed target build of enclo-container-client for this architecture"
            );
        }
        if !self.services.shims.programs.is_empty() {
            self.services.shims.validate()?;
            ensure!(
                self.services.client().is_some()
                    && self.services.secrets.is_some(),
                "services.shims requires the secrets proxy and an installed target build of enclo-container-client for this architecture"
            );
        }
        if self.services.agent_skills.enabled {
            ensure!(
                self.services.client().is_some(),
                "services.agent_skills requires an installed target build of enclo-container-client for this architecture"
            );
            ensure!(
                !self.services.agent_skills.agents.is_empty(),
                "services.agent_skills.agents must not be empty when enabled"
            );
        }
        if let Some(secrets) = &self.services.secrets {
            ensure!(
                secrets.remote_proxy_port > 0,
                "remote_proxy_port must be nonzero"
            );
        }

        ensure!(
            self.target.host.is_some() == self.target.ssh.is_empty(),
            "target must select exactly one of ssh or host"
        );
        if let Some(name) = &self.target.host {
            crate::profiles::validate_name(name)?;
            ensure!(
                self.target.config.is_none(),
                "target.config applies only to external SSH targets"
            );
        } else {
            let host = &self.target.ssh;
            ensure!(
                !host.is_empty()
                    && !host.starts_with('-')
                    && !host.chars().any(|c| c.is_whitespace() || c.is_control()),
                "target.ssh must be an SSH destination, not options"
            );
        }
        for forward in &self.forwards {
            ensure!(
                !forward.spec.is_empty() && !forward.spec.chars().any(char::is_control),
                "forward specification must not be empty or contain control characters"
            );
        }
        for (name, value) in &self.session.env {
            ensure!(
                !name.is_empty()
                    && name.bytes().enumerate().all(|(i, c)| c == b'_'
                        || c.is_ascii_alphabetic()
                        || (i > 0 && c.is_ascii_digit())),
                "invalid environment variable name: {name}"
            );
            ensure!(
                !value.contains('\0'),
                "environment values must not contain NUL"
            );
        }
        ensure!(
            !self
                .session
                .workdir
                .as_ref()
                .is_some_and(|p| p.contains('\0')),
            "working directory must not contain NUL"
        );
        Ok(())
    }

    pub async fn resolve_host(
        &mut self,
        config_root: &Path,
        runtime_root: Option<&Path>,
        state_root: Option<&Path>,
        start: bool,
    ) -> Result<()> {
        if let Some(name) = &self.target.host {
            let machine = crate::local_container::LocalContainer::new(
                name,
                config_root,
                runtime_root,
                state_root,
            )?;
            if start {
                machine.start().await?;
            }
            machine.resolve(self).await?;
        }
        Ok(())
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new("ssh");
        if let Some(config) = &self.target.config {
            cmd.arg("-F").arg(config);
        }
        // Authentication/host selection still come from normal SSH config.
        // Lifecycle, trust, and forwarding behavior are explicitly controlled.
        cmd.args([
            "-o",
            "BatchMode=yes",
            "-o",
            "StrictHostKeyChecking=yes",
            "-o",
            "ConnectTimeout=10",
            "-o",
            "ConnectionAttempts=1",
            "-o",
            "ServerAliveInterval=5",
            "-o",
            "ServerAliveCountMax=3",
            "-o",
            "ControlPersist=no",
            "-o",
            "ForkAfterAuthentication=no",
            "-o",
            "ForwardAgent=no",
            "-o",
            "ForwardX11=no",
            "-o",
            "PermitLocalCommand=no",
            "-o",
            "RemoteCommand=none",
        ]);
        cmd.kill_on_drop(true);
        cmd
    }

    fn independent(&self) -> Command {
        let mut cmd = self.command();
        cmd.args([
            "-S",
            "none",
            "-o",
            "ControlMaster=no",
            "-o",
            "ClearAllForwardings=yes",
        ]);
        cmd
    }
}

/// Each connection name gets a private, stable control socket namespace.
/// No files are created by merely resolving a connection for a shell.
#[derive(Clone)]
struct Runtime {
    dir: PathBuf,
}
impl Runtime {
    fn resolve(profile: &Path, root: Option<&Path>) -> Result<Self> {
        let dir = crate::connection_runtime::directory(profile, root)?;
        Ok(Self { dir })
    }
    fn socket(&self) -> PathBuf {
        self.dir.join("ssh-control")
    }
    fn check_directory(&self) -> Result<()> {
        let meta = fs::symlink_metadata(&self.dir).context(
            "services are not started; run enclo connections run --profile <file> first",
        )?;
        ensure!(
            meta.is_dir() && meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o077 == 0,
            "connection runtime directory must be owned by you with mode 0700"
        );
        Ok(())
    }
    fn lock(&self) -> Result<File> {
        crate::connection_runtime::prepare(&self.dir)?;
        self.check_directory()?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(self.dir.join("lock"))?;
        ensure!(
            unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0,
            "services already have a foreground supervisor"
        );
        Ok(file)
    }
    async fn check(&self, profile: &ConnectionProfile) -> Result<()> {
        self.check_directory()?;
        ensure!(
            self.dir.join("ready").is_file(),
            "services are not ready; run enclo connections run --profile <file> first"
        );
        ensure!(
            fs::read_to_string(self.dir.join("ready"))? == profile_revision(profile)?,
            "profile differs from running services; reload services first"
        );
        self.transport_check(profile).await
    }
    async fn transport_check(&self, profile: &ConnectionProfile) -> Result<()> {
        self.check_directory()?;
        let mut cmd = self.control_command("check");
        cmd.arg(&profile.target.ssh);
        let output = tokio::time::timeout(Duration::from_secs(3), cmd.output())
            .await?
            .context("launch ssh for transport check; ensure OpenSSH is available on PATH")?;
        ensure!(
            output.status.success(),
            "service transport is unavailable; run enclo connections run --profile <file> first"
        );
        Ok(())
    }

    /// A remote session multiplexed over the service transport; it ends with it.
    fn session_command(&self) -> Command {
        let mut cmd = Command::new("ssh");
        cmd.args(["-F", "none", "-S"])
            .arg(self.socket())
            .args(["-o", "ControlMaster=no", "-T"]);
        cmd.kill_on_drop(true);
        cmd
    }
    fn control_command(&self, operation: &str) -> Command {
        // Control requests use the existing master, not host configuration.
        // In particular, don't accidentally add forwards from ~/.ssh/config.
        let mut cmd = Command::new("ssh");
        cmd.args(["-F", "none", "-S"])
            .arg(self.socket())
            .args(["-O", operation]);
        cmd.kill_on_drop(true);
        cmd
    }
}

pub struct SshMachine(ConnectionProfile);
#[async_trait]
impl Machine for SshMachine {
    fn ownership(&self) -> MachineOwnership {
        MachineOwnership::External
    }
    async fn ensure_available(&mut self) -> Result<()> {
        let mut cmd = self.0.independent();
        cmd.args(["-T", "-n"]).arg(&self.0.target.ssh).arg("true");
        ensure!(
            tokio::time::timeout(Duration::from_secs(15), cmd.status())
                .await??
                .success(),
            "SSH target is not accessible"
        );
        Ok(())
    }
    async fn stop(&mut self) -> Result<()> {
        bail!("external SSH machines are not managed by enclo")
    }
}

pub struct SshServices {
    profile: ConnectionProfile,
    runtime: Runtime,
    owner: bool,
    child: Option<Child>,
    lock: Option<File>,
    owns_socket: bool,
    prepared: Option<host_services::Prepared>,
    host: Option<host_services::HostServices>,
    web: Option<web::Service>,
    tunnel: Option<tunnel::Service>,
    persistent_tunnels: BTreeMap<u16, u16>,
    persistent_sites: web::PersistentSites,
    source_revision: Option<String>,
    desktop: Option<crate::desktop::Desktop>,
    /// The resolved target, for connections that claim it.
    identity: Option<String>,
    claim: Option<claim::Holder>,
    /// Take the target over on the next start; cleared once used.
    replace: bool,
}
#[async_trait]
impl Services for SshServices {
    async fn ensure_ready(&mut self) -> Result<()> {
        if !self.owner {
            return self.runtime.check(&self.profile).await;
        }
        if self.child.is_some() {
            return self.runtime.check(&self.profile).await;
        }
        self.lock = Some(self.runtime.lock()?);
        if let Err(error) = self.start().await {
            return Err(with_cleanup(error, self.stop().await));
        }
        Ok(())
    }
    /// Every teardown step runs even when an earlier one fails, so a failure
    /// cannot leave host services, remote settings or the desktop behind.
    async fn stop(&mut self) -> Result<()> {
        if !self.owner {
            return Ok(());
        }
        let mut errors = Vec::new();
        if self.owns_socket {
            let _ = fs::remove_file(self.runtime.dir.join("ready"));
        }
        if let Some(claim) = self.claim.take() {
            claim.release().await;
        }
        if let Some(tunnel) = self.tunnel.take() {
            self.persistent_tunnels = tunnel.stop().await;
        }
        let mut routes_withdrawn = false;
        if let Some(web) = self.web.take() {
            (self.persistent_sites, routes_withdrawn) = web.stop().await;
        }
        // Dropping the child afterwards still kills it if termination failed.
        if let Some(mut child) = self.child.take() {
            if let Err(error) = terminate(&mut child).await {
                errors.push(error.context("stop SSH service transport"));
            }
        }
        if routes_withdrawn {
            if let Err(error) = remove_if_present(&self.runtime.dir.join(web::JOURNAL)) {
                errors.push(error.context("remove web recovery journal"));
            }
        }
        if let Some(mut desktop) = self.desktop.take() {
            if let Err(error) = desktop.stop().await {
                errors.push(error.context("stop desktop proxies"));
            }
        }
        if let Some(mut host) = self.host.take() {
            if let Err(error) = host.stop(&self.profile).await {
                errors.push(error.context("stop host services"));
            }
        }
        // Keep the directory and lock inode stable to avoid lock replacement races.
        if self.owns_socket {
            let _ = fs::remove_file(self.runtime.dir.join("services-env"));
            let _ = fs::remove_file(self.runtime.dir.join("ready"));
            if let Err(error) = remove_if_present(&self.runtime.socket()) {
                errors.push(error.context("remove SSH control socket"));
            }
        }
        self.owns_socket = false;
        self.lock = None;
        combine(errors)
    }
    async fn wait(&mut self) -> Result<()> {
        if let Some(child) = &mut self.child {
            if let Some(claim) = &mut self.claim {
                tokio::select! {
                    status = child.wait() => bail!("SSH service transport exited: {}", status?),
                    status = claim.lost() => bail!("the claim on the target ended: {status}"),
                }
            }
            let status = child.wait().await?;
            bail!("SSH service transport exited: {status}");
        }
        loop {
            self.runtime.check(&self.profile).await?;
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }
}
impl SshServices {
    async fn start(&mut self) -> Result<()> {
        // Caddy being unreachable must not block services that don't need it;
        // recovery keeps its journal and retries on a later start.
        let replace = std::mem::take(&mut self.replace);
        web::recover(&self.runtime, &self.profile).await;
        self.retire_orphans().await?;
        // Connections that publish to the target claim it; refuse early when
        // another supervisor here already serves the same target.
        self.identity = None;
        if self.profile.services.client().is_some() {
            let identity = claim::identity(&self.profile).await?;
            claim::check_local(&self.runtime, &identity, replace).await?;
            self.identity = Some(identity);
        }
        self.owns_socket = true;
        let _ = fs::remove_file(self.runtime.dir.join("ready"));
        // A killed supervisor can leave the prior generation's environment pointer.
        let _ = fs::remove_file(self.runtime.dir.join("services-env"));
        if self.runtime.socket().exists() {
            fs::remove_file(self.runtime.socket())?;
        }
        if self.prepared.is_some() || self.profile.services.client().is_some() {
            self.host = Some(host_services::HostServices::new(
                self.prepared.clone(),
                &self.runtime.dir,
            )?);
            self.host.as_mut().unwrap().start().await?;
        }
        if let Some(plan) = &self.profile.local_desktop {
            self.desktop = Some(crate::desktop::Desktop::start(plan.clone()).await?);
        }
        let mut cmd = self.profile.command();
        cmd.args(["-M", "-N", "-T", "-n", "-o", "ExitOnForwardFailure=yes"])
            .arg("-S")
            .arg(self.runtime.socket());
        // Start the master without any inherited forwards, then add exactly
        // the profile's requested forwards through its control interface.
        cmd.args(["-o", "ClearAllForwardings=yes"])
            .arg(&self.profile.target.ssh);
        let log_target = enclo_logging::Target::from_env()?;
        let log_path = self.runtime.dir.join("ssh.log");
        let log = log_target.open(&log_path)?;
        let log_location = log_target.location(&log_path);
        cmd.stdout(log.try_clone()?).stderr(log);
        self.child = Some(cmd.spawn()?);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        loop {
            if let Some(status) = self.child.as_mut().unwrap().try_wait()? {
                bail!("SSH transport startup failed: {status}; log: {log_location}");
            }
            if self.runtime.transport_check(&self.profile).await.is_ok() {
                break;
            }
            ensure!(
                tokio::time::Instant::now() < deadline,
                "SSH transport readiness timed out; log: {log_location}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        if let Some(config) = &self.profile.services.web {
            self.web = Some(
                web::Service::start(
                    config,
                    &self.runtime,
                    &self.profile.target.ssh,
                    self.child
                        .as_ref()
                        .and_then(Child::id)
                        .context("SSH master exited during startup")?,
                    &self.persistent_sites,
                )
                .await?,
            );
        }
        let mut forwards = self.profile.forwards.clone();
        if let Some(host) = &mut self.host {
            forwards.extend(host.prepare_remote(&self.profile).await?);
            // Claim before forwarding into the target or publishing settings.
            if let Some(client) = host.remote_client(&self.profile) {
                let connection = self
                    .runtime
                    .dir
                    .file_name()
                    .and_then(|n| n.to_str())
                    .context("connection runtime has no name")?
                    .to_owned();
                self.claim = Some(
                    claim::Holder::acquire(
                        &self.runtime,
                        &self.profile.target.ssh,
                        &client,
                        &connection,
                        replace,
                    )
                    .await?,
                );
            }
        }
        for forward in &forwards {
            let mut cmd = self.runtime.control_command("forward");
            cmd.arg(match forward.direction {
                Direction::Local => "-L",
                Direction::Remote => "-R",
            })
            .arg(&forward.spec)
            .arg(&self.profile.target.ssh);
            ensure!(
                tokio::time::timeout(Duration::from_secs(10), cmd.status())
                    .await??
                    .success(),
                "failed to establish forward: {}",
                forward.spec
            );
        }
        if self.profile.services.tunnels_enabled() {
            self.tunnel = Some(
                tunnel::Service::start(
                    &self.runtime,
                    &self.profile.target.ssh,
                    tunnel::Policy::new(
                        self.profile.services.tunnel.as_ref().unwrap(),
                        self.profile.services.web.as_ref().map(|w| w.admin.port()),
                    ),
                    &self.persistent_tunnels,
                )
                .await?,
            );
        }
        if let Some(host) = &mut self.host {
            ensure!(
                !host.exited()?,
                "host secrets service exited during startup; inspect service diagnostics"
            );
            host.publish(&self.profile).await?;
            if let Some(file) = host.environment_file() {
                host_services::private_write(
                    &self.runtime.dir.join("services-env"),
                    file.as_bytes(),
                )?;
            }
        }
        // Socket existence alone isn't service readiness: all forwards must succeed.
        fs::write(
            self.runtime.dir.join("ready"),
            profile_revision(&self.profile)?.as_bytes(),
        )?;
        Ok(())
    }
}

impl SshServices {
    /// We hold the services lock, which the kernel releases however its previous
    /// holder exits. A live transport or secrets group in this runtime therefore
    /// belongs to a supervisor that is gone (for example killed by SIGKILL or the
    /// OOM killer); retire them instead of failing every later start.
    async fn retire_orphans(&self) -> Result<()> {
        if let Err(error) = host_services::retire_orphan(&self.runtime.dir).await {
            tracing::warn!(
                error = format!("{error:#}"),
                "could not retire orphaned host secrets service"
            );
        }
        if self.runtime.transport_check(&self.profile).await.is_err() {
            return Ok(());
        }
        tracing::warn!("retiring SSH service transport left by a supervisor that no longer runs");
        eprintln!("Retiring a service transport left by a stopped supervisor");
        let exit = tokio::time::timeout(
            Duration::from_secs(5),
            self.runtime
                .control_command("exit")
                .arg(&self.profile.target.ssh)
                .output(),
        )
        .await
        .context("retire orphaned SSH service transport: timed out")?
        .context("retire orphaned SSH service transport")?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while self.runtime.transport_check(&self.profile).await.is_ok() {
            ensure!(
                tokio::time::Instant::now() < deadline,
                "a service transport from a stopped supervisor is still running and did not exit: {}",
                String::from_utf8_lossy(&exit.stderr).trim()
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        Ok(())
    }
}

/// Keeps the original failure while reporting a failed cleanup alongside it.
fn with_cleanup(error: anyhow::Error, cleanup: Result<()>) -> anyhow::Error {
    match cleanup {
        Ok(()) => error,
        Err(cleanup) => error.context(format!(
            "cleanup after this failure also failed ({cleanup:#})"
        )),
    }
}
fn combine(errors: Vec<anyhow::Error>) -> Result<()> {
    let mut errors = errors.into_iter();
    let Some(first) = errors.next() else {
        return Ok(());
    };
    let rest = errors.map(|e| format!("{e:#}")).collect::<Vec<_>>();
    if rest.is_empty() {
        return Err(first);
    }
    bail!("{first:#}; {}", rest.join("; "))
}
fn remove_if_present(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(anyhow::Error::from(e).context(format!("remove {}", path.display()))),
    }
}

pub struct SshSessions {
    profile: ConnectionProfile,
    args: Vec<String>,
    environment_file: Option<String>,
}
#[async_trait]
impl Sessions for SshSessions {
    type Handle = Child;
    async fn open(&mut self) -> Result<Child> {
        let mut cmd = self.profile.independent();
        cmd.arg(if self.args.is_empty() { "-t" } else { "-T" })
            .arg(&self.profile.target.ssh);
        let mut script = session_command(
            &self.profile.session,
            &self.args,
            self.environment_file.is_none(),
        )?;
        if let Some(file) = &self.environment_file {
            let command = script.unwrap_or_else(|| "exec \"${SHELL:-/bin/sh}\"".into());
            script = Some(format!(". {} || exit; {command}", quote(file)));
        }
        if let Some(script) = script {
            cmd.arg(script);
        }
        Ok(cmd
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .spawn()
            .context("launch SSH session; ensure OpenSSH is available on PATH")?)
    }
    async fn close(&mut self, handle: &mut Child) -> Result<()> {
        terminate(handle).await
    }
    async fn wait(&mut self, handle: &mut Child) -> Result<i32> {
        Ok(exit_code(handle.wait().await?))
    }
}

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}
fn session_command(config: &SessionConfig, args: &[String], login: bool) -> Result<Option<String>> {
    ensure!(
        !args.iter().any(|s| s.contains('\0')),
        "command arguments must not contain NUL"
    );
    if args.is_empty() && config.workdir.is_none() && config.env.is_empty() {
        return Ok(None);
    }
    let mut script = String::new();
    for (key, value) in &config.env {
        script.push_str(&format!("export {key}={}; ", quote(value)));
    }
    if let Some(dir) = &config.workdir {
        script.push_str(&format!("cd -- {} || exit; ", quote(dir)));
    }
    script.push_str("exec ");
    if args.is_empty() {
        script.push_str(if login {
            "\"${SHELL:-/bin/sh}\" -l"
        } else {
            "\"${SHELL:-/bin/sh}\""
        });
    } else {
        script.push_str(&args.iter().map(|s| quote(s)).collect::<Vec<_>>().join(" "));
    }
    Ok(Some(script))
}
fn exit_code(status: ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(1))
}
async fn terminate(child: &mut Child) -> Result<()> {
    if child.try_wait()?.is_none() {
        child.kill().await?;
    }
    child.wait().await?;
    Ok(())
}

fn environment(
    profile: ConnectionProfile,
    path: &Path,
    root: Option<&Path>,
    owner: bool,
    workdir: Option<String>,
    args: Vec<String>,
) -> Result<Environment<SshMachine, SshServices, SshSessions>> {
    let runtime = Runtime::resolve(path, root)?;
    let environment_file =
        if profile.services.secrets.is_some() || profile.services.client().is_some() {
            Some(
                fs::read_to_string(runtime.dir.join("services-env"))
                    .context("services environment is not ready")?,
            )
        } else {
            None
        };
    let mut session_profile = profile.clone();
    if let Some(workdir) = workdir {
        session_profile.session.workdir = Some(workdir);
    }
    Ok(Environment::new(
        SshMachine(profile.clone()),
        SshServices {
            profile: profile.clone(),
            runtime,
            owner,
            child: None,
            lock: None,
            owns_socket: false,
            prepared: None,
            host: None,
            web: None,
            tunnel: None,
            persistent_tunnels: BTreeMap::new(),
            persistent_sites: BTreeMap::new(),
            source_revision: None,
            desktop: None,
            identity: None,
            claim: None,
            replace: false,
        },
        SshSessions {
            profile: session_profile,
            args,
            environment_file,
        },
    ))
}

async fn interrupted() -> Result<()> {
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    tokio::select! { result = tokio::signal::ctrl_c() => result?, _ = terminate.recv() => () }
    Ok(())
}

fn profile_revision(profile: &ConnectionProfile) -> Result<String> {
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(profile)?)
    ))
}

pub async fn shell(
    path: &Path,
    root: Option<&Path>,
    config_root: &Path,
    state_root: Option<&Path>,
    workdir: Option<String>,
    args: Vec<String>,
    replace: bool,
) -> Result<i32> {
    ensure!(
        !workdir.as_ref().is_some_and(|dir| dir.contains('\0')),
        "working directory must not contain NUL"
    );
    ConnectionProfile::load(path)?;
    supervisor::ensure_running(path, root, config_root, state_root, replace).await?;
    let mut profile = ConnectionProfile::load(path)?;
    profile
        .resolve_host(config_root, root, state_root, false)
        .await?;
    let runtime = Runtime::resolve(path, root)?;
    runtime.check(&profile).await?;
    let mut env = environment(profile.clone(), path, root, false, workdir, args)?;
    let registry = crate::session_registry::Registry::resolve(path, root)?;
    let id = env.open_session().await?;
    let registration = match registry
        .register_with_config(profile.target.ssh.clone(), profile.target.config.clone())
    {
        Ok(registration) => registration,
        Err(error) => {
            env.close_session(id).await?;
            return Err(error);
        }
    };
    eprintln!("Session {}", registration.info.id);
    tracing::info!(connection = %path.display(), session = %registration.info.id, "session opened");
    let result = loop {
        tokio::select! {
            result = env.wait_session(id) => break result,
            result = interrupted() => break result.map(|_| 130),
            request = registration.next_request() => {
                match request {
                    Ok(Some(mut reply)) => {
                        match env.close_session(id).await {
                            Ok(()) => { let _ = reply.confirm().await; break Ok(143); }
                            Err(error) => { let _ = reply.reject(&error.to_string()).await; }
                        }
                    }
                    Ok(None) => (),
                    Err(error) => tracing::warn!("session control request failed: {error}"),
                }
            }
        }
    };
    env.close_session(id).await?;
    tracing::info!(connection = %path.display(), session = %registration.info.id, "session closed");
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn agent_skills_require_a_client_and_validate_destinations() {
        let base = "[target]\nssh='example'\n";
        for settings in [
            "[services.agent_skills]\nenabled=true",
            "[services.agent_skills]\nenabled=true\nagents=[]",
            "[services.agent_skills]\nenabled=true\nagents=['codex']",
        ] {
            let result = toml::from_str::<ConnectionProfile>(&format!("{base}{settings}"))
                .and_then(|p| p.validate().map(|_| p).map_err(serde::de::Error::custom));
            assert!(result.is_err());
        }
        let mut profile: ConnectionProfile = toml::from_str(&format!("{base}[services.secrets]\nconfig='secrets.toml'\n[services.agent_skills]\nenabled=true")).unwrap();
        assert!(profile.validate().is_err());
        profile.services.client = Some("client".into());
        profile.validate().unwrap();
        assert_eq!(
            serde_json::to_value(&profile.services.agent_skills.agents).unwrap(),
            serde_json::json!(["agents", "claude"])
        );
    }
    #[test]
    fn shims_require_the_proxy_client_and_plain_program_names() {
        let base = "[target]\nssh='example'\n";
        let secrets = "[services.secrets]\nconfig='secrets.toml'\n";
        let profile = |text: &str| {
            toml::from_str::<ConnectionProfile>(&format!("{base}{text}")).map(|mut p| {
                p.services.client = Some("client".into());
                p
            })
        };
        let valid = profile(&format!("{secrets}[services.shims]\nprograms=['gh','npm']")).unwrap();
        valid.validate().unwrap();
        assert_eq!(valid.services.shims.programs, ["gh", "npm"]);
        for programs in ["['enclo']", "['enclo-web']", "['../gh']", "['']", "['-x']"] {
            let p = profile(&format!("{secrets}[services.shims]\nprograms={programs}")).unwrap();
            assert!(p.validate().is_err(), "{programs}");
        }
        assert!(profile("[services.shims]\nprograms=['gh']")
            .unwrap()
            .validate()
            .is_err());
        assert!(profile("[services.shims]\nprogram=['gh']").is_err());
        // The resolved client is never read from the profile.
        assert!(
            toml::from_str::<ConnectionProfile>(&format!("{base}[services]\nclient='c'")).is_err()
        );
    }
    #[test]
    fn tunnel_host_port_allowlist_is_validated() {
        let base = "[target]\nssh='example'\n";
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("enclo-tunnel"), "").unwrap();
        let profile = |tunnel: &str| {
            let mut p: ConnectionProfile =
                toml::from_str(&format!("{base}[services.tunnel]\nenabled=true\n{tunnel}"))
                    .unwrap();
            p.services.client = Some(dir.path().join("client"));
            p
        };
        profile("").validate().unwrap();
        profile("host_ports=['8000-8999', 3000]")
            .validate()
            .unwrap();
        assert!(profile("host_ports=['22']").validate().is_err());
        assert!(toml::from_str::<ConnectionProfile>(&format!(
            "{base}[services.tunnel]\nenabled=true\nhost_ports=['x']"
        ))
        .is_err());
    }
    #[test]
    fn cleanup_failures_keep_the_original_error() {
        let original = anyhow::anyhow!("transport failed");
        let error = with_cleanup(original, Err(anyhow::anyhow!("rm failed")));
        assert_eq!(error.root_cause().to_string(), "transport failed");
        let text = format!("{error:#}");
        assert!(
            text.contains("rm failed") && text.ends_with("transport failed"),
            "{text}"
        );
        assert_eq!(
            with_cleanup(anyhow::anyhow!("only"), Ok(())).to_string(),
            "only"
        );
        combine(vec![]).unwrap();
        assert_eq!(
            combine(vec![anyhow::anyhow!("a")]).unwrap_err().to_string(),
            "a"
        );
        assert_eq!(
            combine(vec![anyhow::anyhow!("a"), anyhow::anyhow!("b")])
                .unwrap_err()
                .to_string(),
            "a; b"
        );
    }
    #[test]
    fn host_target_schema_is_exclusive() {
        let profile: ConnectionProfile = toml::from_str("[target]\nhost='dev'").unwrap();
        profile.validate().unwrap();

        for target in [
            "ssh='host'\nhost='dev'",
            "host='../dev'",
            "host='dev'\nconfig='ssh_config'",
            "",
        ] {
            let profile: ConnectionProfile =
                toml::from_str(&format!("[target]\n{target}")).unwrap();
            assert!(profile.validate().is_err());
        }
    }
    #[test]
    fn profile_rejects_unknown_fields_and_option_destinations() {
        for text in [
            "[target]\nssh='-oProxyCommand=bad'",
            "[target]\nssh='host name'",
            "[target]\nssh='host'\nimage='wrong'",
        ] {
            let result = toml::from_str::<ConnectionProfile>(text)
                .and_then(|p| p.validate().map(|_| p).map_err(serde::de::Error::custom));
            assert!(result.is_err());
        }
    }
    #[test]
    fn remote_command_quotes_arguments_and_environment() {
        let config = SessionConfig {
            workdir: Some("/tmp/a b".into()),
            env: BTreeMap::from([("VALUE".into(), "$(touch bad)'".into())]),
        };
        let script = session_command(
            &config,
            &["printf".into(), "%s".into(), "a' b;$(false)".into()],
            true,
        )
        .unwrap()
        .unwrap();
        assert_eq!(script, "export VALUE='$(touch bad)'\\'''; cd -- '/tmp/a b' || exit; exec 'printf' '%s' 'a'\\'' b;$(false)'");
    }
}
