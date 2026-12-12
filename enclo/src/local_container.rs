//! Local Podman machines. No host systemd, D-Bus, or persistent enclo daemon.
mod engine;
mod features;
mod hostname;
mod init;
pub mod instance_volumes;
mod rename;
mod ssh_export;
use anyhow::{bail, ensure, Context, Result};
use engine::podman;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    os::{
        fd::AsFd,
        unix::{fs::OpenOptionsExt, io::AsRawFd},
    },
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{io::AsyncWriteExt, process::Command};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Config {
    container: Container,
    ssh: Ssh,
    #[serde(default)]
    systemd: Systemd,
    #[serde(
        default,
        skip_serializing_if = "instance_volumes::HomeConfig::disabled"
    )]
    home: instance_volumes::HomeConfig,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    instance_volumes: Vec<instance_volumes::InstanceVolume>,
    #[serde(default, skip_serializing_if = "features::NestedPodman::disabled")]
    nested_podman: features::NestedPodman,
    #[serde(default, skip_serializing_if = "features::Gpu::disabled")]
    gpu: features::Gpu,
    #[serde(
        default,
        skip_serializing_if = "crate::desktop::DesktopConfig::disabled"
    )]
    desktop: crate::desktop::DesktopConfig,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Container {
    #[serde(default, skip_serializing)]
    init: init::InitConfig,
    image: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hostname: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    timezone: Option<String>,
    // Podman can update this live. Check the inspected value separately from
    // the fingerprint of settings that require recreation.
    #[serde(default, skip_serializing)]
    pids_limit: Option<i64>,
    #[serde(default, deserialize_with = "crate::volume_mapping::deserialize")]
    volumes: Vec<String>,
    #[serde(default)]
    env: Vec<String>,
    #[serde(default)]
    devices: Vec<String>,
    #[serde(default)]
    keep_groups: bool,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Ssh {
    user: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    host_port: Option<std::num::NonZeroU16>,
}
#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Systemd {
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    mask: Vec<String>,
}
impl Systemd {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.enabled || self.mask.is_empty(),
            "systemd.mask requires systemd.enabled = true"
        );
        for unit in &self.mask {
            ensure!(
                !unit.starts_with('-')
                    && !unit.starts_with('.')
                    && unit.len() <= 255
                    && unit.contains('.')
                    && unit
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.@:".contains(&b)),
                "invalid systemd mask unit: {unit}"
            );
            ensure!(
                unit != "enclo-sshd.service",
                "cannot mask enclo-sshd.service: SSH access is required"
            );
        }
        Ok(())
    }
    fn bootstrap(&self) -> String {
        if self.enabled {
            let mut script = String::from("set -eu\n");
            // Enclo owns port 22 and its authorized-key configuration. Images may
            // enable a distro SSH daemon (or socket activation) by default.
            script.push_str("systemctl --root=/ mask -- 'sshd.service' 'sshd.socket' 'ssh.service' 'ssh.socket'");
            for unit in &self.mask {
                script.push_str(&format!(" '{unit}'"));
            }
            script.push('\n');
            script.push_str("exec /sbin/init\n");
            script
        } else {
            format!("set -eu\nssh-keygen -A\nmkdir -p /run/sshd\nsh /run/enclo-ssh/sshd-path.sh\ntouch /run/enclo-ssh-prepared\nexec {SSHD} -D -e -f {SSHD_RUNTIME_CONFIG}\n")
        }
    }
}
/// sshd's configuration as written to the read-only bootstrap mount.
const SSHD_BASE_CONFIG: &str = "/run/enclo-ssh/sshd_config";
/// The configuration sshd runs with: the base plus, when this sshd accepts it,
/// a session PATH. Written in the container before each sshd start.
const SSHD_RUNTIME_CONFIG: &str = "/run/enclo-sshd_config";
/// Present while the running sshd ignores the session PATH (see `sshd_path_script`).
const SSHD_PATH_SKIPPED: &str = "/run/enclo-sshd-path-skipped";
const SSHD: &str = "/usr/sbin/sshd";

fn sshd_config(user: &str) -> String {
    format!("Port 22\nListenAddress 0.0.0.0\nHostKey /etc/ssh/ssh_host_ed25519_key\nAuthorizedKeysFile /run/enclo-ssh/authorized_keys\nPasswordAuthentication no\nKbdInteractiveAuthentication no\nUsePAM no\nPermitRootLogin prohibit-password\nAllowUsers {user}\nAllowTcpForwarding yes\nAllowStreamLocalForwarding yes\nGatewayPorts no\nStrictModes yes\nPidFile /run/enclo-sshd.pid\nSubsystem sftp internal-sftp\n")
}

/// Session PATH: the SSH user's `~/.local/bin` first, then the usual system
/// directories, including the sbin directories that sshd's default PATH has.
fn session_path(home: &str) -> String {
    format!("{home}/.local/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin")
}

/// Root script run before every sshd start. It writes the configuration sshd
/// runs with, putting the SSH user's `~/.local/bin` first on PATH for every
/// SSH session, including non-interactive commands that read no shell
/// profile. The installed container client keeps `enclo` and its proxy shims
/// there. sshd's own default PATH omits it and SetEnv cannot expand `~`, so
/// the home directory is resolved in the container.
///
/// SetEnv needs OpenSSH 7.8 or later (Ubuntu 18.04 and CentOS 7 ship older
/// versions). The candidate is checked with `sshd -t` and the base
/// configuration is used unchanged, with a warning, when it is rejected, so
/// SSH access never depends on it. Unusual home paths are skipped for the
/// same reason. The script always leaves a usable configuration.
fn sshd_path_script(user: &str, base: &str, output: &str, skipped: &str, sshd: &str) -> String {
    let path = session_path("$home");
    format!(
        "umask 077\n\
         rm -f '{skipped}'\n\
         cat '{base}' > '{output}.tmp' && mv -f '{output}.tmp' '{output}' || exit 1\n\
         home=$(getent passwd '{user}' | cut -d: -f6) || home=\n\
         case \"$home\" in\n\
         /*[!A-Za-z0-9_./-]*) exit 0 ;;\n\
         /*) ;;\n\
         *) exit 0 ;;\n\
         esac\n\
         {{ cat '{base}' && printf 'SetEnv \"PATH=%s\"\\n' \"{path}\"; }} > '{output}.tmp' || exit 0\n\
         if '{sshd}' -t -f '{output}.tmp' >/dev/null 2>&1; then\n\
         mv -f '{output}.tmp' '{output}'\n\
         else\n\
         rm -f '{output}.tmp'\n\
         echo 'enclo: sshd rejected SetEnv (it requires OpenSSH 7.8 or later); SSH sessions use the default PATH, without ~/.local/bin' >&2\n\
         touch '{skipped}'\n\
         fi\n\
         exit 0\n"
    )
}

fn sshd_unit() -> String {
    format!("[Unit]\nDescription=Enclo SSH access\nAfter=network.target\n[Service]\nExecStartPre=/usr/bin/mkdir -p /run/sshd\nExecStartPre=/bin/sh /run/enclo-ssh/sshd-path.sh\nExecStart={SSHD} -D -e -f {SSHD_RUNTIME_CONFIG}\nRestart=on-failure\nKillMode=process\n[Install]\nWantedBy=multi-user.target\n")
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Endpoint {
    pub name: String,
    pub container_id: String,
    pub running: bool,
    pub port: Option<u16>,
    pub state_directory: PathBuf,
    pub home: Option<instance_volumes::VolumeMount>,
    pub instance_volumes: Vec<instance_volumes::InstanceVolumeSpec>,
}

/// How long a host operation waits for another one on the same host. A first
/// start can include an image pull and slow initialization hooks.
const LOCK_WAIT: Duration = Duration::from_secs(30 * 60);

pub struct LocalContainer {
    name: String,
    podman_name: String,
    scope: String,
    config: PathBuf,
    dir: PathBuf,
    state_root: PathBuf,
    state: PathBuf,
}
impl LocalContainer {
    pub fn new(
        name: &str,
        config_root: &Path,
        runtime_root: Option<&Path>,
        state_root: Option<&Path>,
    ) -> Result<Self> {
        ensure!(
            unsafe { libc::geteuid() } != 0,
            "local machines require rootless Podman; run enclo as your normal user"
        );
        crate::profiles::validate_name(name)?;
        let root = if config_root.is_absolute() {
            config_root.to_owned()
        } else {
            std::env::current_dir()?.join(config_root)
        };
        let root = root
            .canonicalize()
            .context("resolve host configuration directory")?;
        let scope = format!("{:x}", Sha256::digest(root.as_os_str().as_encoded_bytes()));
        let dir = crate::connection_runtime::connections_dir(runtime_root)
            .parent()
            .unwrap()
            .join("containers")
            .join(name);
        let mut state_root = crate::state::directory(state_root);
        if state_root.is_relative() {
            state_root = std::env::current_dir()?.join(state_root);
        }
        let state = state_root.join("containers").join(&scope[..12]).join(name);
        Ok(Self {
            state_root,
            state,
            name: name.into(),
            podman_name: format!("enclo-{}-{name}", &scope[..12]),
            scope,
            config: root.join("hosts").join(format!("{name}.toml")),
            dir,
        })
    }
    /// Exclusive lifecycle lock (start, stop, recreate, rename, ...). Waits for
    /// an operation already in progress, such as a long first start, instead
    /// of failing.
    async fn lock(&self) -> Result<File> {
        self.lock_with(libc::LOCK_EX).await
    }
    /// Shared lock for reading a consistent endpoint: concurrent resolutions
    /// proceed together but wait for any lifecycle operation to finish.
    async fn lock_shared(&self) -> Result<File> {
        self.lock_with(libc::LOCK_SH).await
    }
    async fn lock_with(&self, operation: libc::c_int) -> Result<File> {
        use std::os::unix::fs::DirBuilderExt;
        // Create the chosen application root, then validate every managed level.
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.state_root)?;
        crate::connection_runtime::validate(&self.state_root)?;
        for path in [
            self.state_root.join("containers"),
            self.state.parent().unwrap().to_owned(),
            self.state.clone(),
        ] {
            private_dir(&path)?;
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(self.state.join("lifecycle.lock"))?;
        let deadline = tokio::time::Instant::now() + LOCK_WAIT;
        let mut announced = false;
        loop {
            if unsafe { libc::flock(file.as_raw_fd(), operation | libc::LOCK_NB) } == 0 {
                return Ok(file);
            }
            let error = std::io::Error::last_os_error();
            ensure!(
                error.kind() == std::io::ErrorKind::WouldBlock,
                "lock host '{}': {error}",
                self.name
            );
            if !announced {
                eprintln!(
                    "Waiting for another lifecycle operation on host '{}' to finish...",
                    self.name
                );
                announced = true;
            }
            ensure!(
                tokio::time::Instant::now() < deadline,
                "container lifecycle operation already in progress on host '{}'; gave up after {} minutes",
                self.name,
                LOCK_WAIT.as_secs() / 60
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    fn config(&self) -> Result<Config> {
        let mut config: Config = toml::from_str(&fs::read_to_string(&self.config).with_context(|| format!("read {}", self.config.display()))?).context("local SSH container config requires [container] and [ssh]; legacy modules are not supported by this backend")?;
        ensure!(
            !config.container.image.is_empty() && !config.container.image.starts_with('-'),
            "invalid container image"
        );
        ensure!(
            !config.ssh.user.is_empty()
                && config
                    .ssh
                    .user
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b)),
            "invalid SSH user"
        );
        // Keep the existing profile fingerprint for the implicit local default.
        if config.container.timezone.as_deref() == Some("local") {
            config.container.timezone = None;
        }
        if let Some(zone) = &config.container.timezone {
            ensure!(
                engine::valid_zone(zone),
                "container.timezone must be local or an installed IANA timezone such as UTC or Europe/Paris"
            );
        }
        config.systemd.validate()?;
        if let Some(limit) = config.container.pids_limit {
            ensure!(
                limit == -1 || limit > 0,
                "container.pids_limit must be positive or -1 for unlimited"
            );
        }
        if let Some(hostname) = &config.container.hostname {
            ensure!(
                hostname.len() <= 64 && hostname.split('.').all(|label| {
                    !label.is_empty() && label.len() <= 63
                        && label.as_bytes()[0].is_ascii_alphanumeric()
                        && label.as_bytes()[label.len() - 1].is_ascii_alphanumeric()
                        && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                }),
                "container.hostname must be a hostname of at most 64 ASCII characters, with alphanumeric labels separated by dots and optional internal hyphens"
            );
        }
        config.normalize_volumes()?;
        config.container.init.validate()?;
        config.validate_features()?;
        Ok(config)
    }
    async fn inspect(&self) -> Result<Option<serde_json::Value>> {
        let exists = podman()
            .args(["container", "exists", &self.podman_name])
            .status()
            .await?;
        if exists.code() == Some(1) {
            return Ok(None);
        }
        ensure!(
            exists.success(),
            "Podman could not check container existence"
        );
        let output = output(podman().args(["inspect", &self.podman_name])).await?;
        let items: Vec<serde_json::Value> = serde_json::from_slice(&output)?;
        let value = items
            .into_iter()
            .next()
            .context("Podman returned no container")?;
        ensure!(
            value["Config"]["Labels"]["io.enclo.scope"].as_str() == Some(&self.scope)
                && value["Config"]["Labels"]["io.enclo.container"].as_str() == Some(&self.name),
            "refusing to use a container not owned by this configuration"
        );
        if let Some(state) = value["Config"]["Labels"]["io.enclo.state"].as_str() {
            let selected = self
                .state
                .canonicalize()
                .unwrap_or_else(|_| self.state.clone());
            ensure!(Some(state) == selected.to_str(), "container belongs to another persistent state directory; use its original --state-dir");
        }
        Ok(Some(value))
    }
    pub async fn status(&self) -> Result<Option<Endpoint>> {
        self.inspect().await?.map(|v| self.endpoint(&v)).transpose()
    }
    fn endpoint(&self, value: &serde_json::Value) -> Result<Endpoint> {
        let port = match value["NetworkSettings"]["Ports"]["22/tcp"].as_array() {
            Some(bindings) => {
                ensure!(
                    bindings.len() == 1 && bindings[0]["HostIp"] == "127.0.0.1",
                    "container SSH must be published only on IPv4 loopback"
                );
                Some(
                    bindings[0]["HostPort"]
                        .as_str()
                        .context("missing SSH port")?
                        .parse()?,
                )
            }
            None => None,
        };
        let id = value["Id"].as_str().context("missing container ID")?;
        ensure!(
            !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid container ID"
        );
        Ok(Endpoint {
            name: self.name.clone(),
            container_id: value["Id"].as_str().context("missing container ID")?.into(),
            running: value["State"]["Running"] == true,
            port,
            state_directory: self.state.clone(),
            instance_volumes: instance_volumes::recorded_volumes(value)?,
            home: value["Config"]["Labels"]["io.enclo.home"]
                .as_str()
                .map(serde_json::from_str)
                .transpose()?,
        })
    }
    pub async fn start(&self) -> Result<Endpoint> {
        // Parse before touching Podman, including for already-existing machines.
        let config = self.config()?;
        let _lock = self.lock().await?;
        self.start_locked(config).await
    }
    async fn start_locked(&self, config: Config) -> Result<Endpoint> {
        if config.nested_podman.enabled && !config.systemd.enabled {
            eprintln!(
                "Warning: host '{}' enables nested Podman without systemd. Runtime state under /run may persist across restarts and prevent nested Podman from starting after a host reboot. Use a systemd-capable image and set [systemd] enabled = true, then recreate the container so Podman's systemd mode manages the temporary runtime mounts.",
                self.name
            );
        }
        let revision = format!("{:x}", Sha256::digest(serde_json::to_vec(&config)?));
        // Also checks that the engine is reachable and rootless before changing anything.
        let engine_uid = engine::keep_id_uid().await?;
        crate::connection_runtime::prepare(&self.dir)?;
        self.migrate_identity()?;
        let bootstrap = self.state.join("bootstrap");
        private_dir(&bootstrap)?;
        let existing = self.inspect().await?;
        if let Some(value) = &existing {
            ensure!(value["Config"]["Labels"]["io.enclo.config"] == revision, "container configuration changed; existing machines are not automatically recreated (use enclo host recreate to apply changes; this discards the writable layer)");
            if let Some(limit) = config.container.pids_limit {
                let actual = value["HostConfig"]["PidsLimit"].as_i64();
                ensure!(
                    actual == Some(limit) || (limit == -1 && actual == Some(0)),
                    "container PID limit differs from configuration; apply it with podman update --pids-limit {limit} {} or recreate the container",
                    self.podman_name
                );
            }
            // A runtime directory can be deleted between starts. The bind mount
            // must still refer to our bootstrap directory, not another namespace.
            let expected = bootstrap.canonicalize()?;
            ensure!(
                value["Mounts"].as_array().is_some_and(|mounts| mounts
                    .iter()
                    .any(|m| m["Destination"] == "/run/enclo-ssh"
                        && m["Source"].as_str() == expected.to_str())),
                "container bootstrap is not in this persistent state directory; use its original --state-dir or enclo host recreate to migrate"
            );
        }
        if existing.is_none() {
            // Before probing the image for accounts or creating a container.
            ensure_image(&config.container.image).await?;
        }
        let volumes = self
            .plan_instance_volumes(&config, existing.as_ref())
            .await?;
        if existing.is_none() {
            self.prepare_instance_volumes(&config, &volumes).await?;
        }
        let key = self.state.join("client_ed25519");
        if !key.exists() {
            output(
                Command::new("ssh-keygen")
                    .args(["-q", "-t", "ed25519", "-N", "", "-f"])
                    .arg(&key),
            )
            .await?;
        }
        let public = output(Command::new("ssh-keygen").arg("-y").arg("-f").arg(&key)).await?;
        atomic_write(bootstrap.join("authorized_keys"), public)?;
        atomic_write(bootstrap.join("sshd_config"), sshd_config(&config.ssh.user))?;
        atomic_write(
            bootstrap.join("sshd-path.sh"),
            sshd_path_script(
                &config.ssh.user,
                SSHD_BASE_CONFIG,
                SSHD_RUNTIME_CONFIG,
                SSHD_PATH_SKIPPED,
                SSHD,
            ),
        )?;
        atomic_write(bootstrap.join("boot.sh"), config.systemd.bootstrap())?;
        if let Some(value) = &existing {
            if value["State"]["Running"] != true {
                output(podman().args(["start", &self.podman_name])).await?;
            }
        } else {
            let mut cmd = podman();
            cmd.args([
                "run",
                "--detach",
                "--name",
                &self.podman_name,
                "--label",
                &format!("io.enclo.scope={}", self.scope),
                "--label",
                &format!("io.enclo.container={}", self.name),
                "--label",
                &format!("io.enclo.config={revision}"),
                "--label",
                &format!("io.enclo.state={}", self.state.canonicalize()?.display()),
                "--network=bridge",
                "--userns=keep-id",
                "--user=0:0",
                "--cgroupns=private",
                "--security-opt=label=disable",
                "--volume",
            ])
            .arg(format!(
                "{}:/run/enclo-ssh:ro",
                bootstrap.canonicalize()?.display()
            ));
            cmd.arg(format!(
                "--publish=127.0.0.1:{}:22",
                config
                    .ssh
                    .host_port
                    .map(|p| p.to_string())
                    .unwrap_or_default()
            ));
            for spec in &volumes {
                let mount = &spec.mount;
                cmd.arg("--volume")
                    .arg(format!("{}:{}:nocopy", mount.volume, mount.path));
                if config.home.enabled && spec.name == "home" {
                    cmd.arg("--label")
                        .arg(format!("io.enclo.home={}", serde_json::to_string(mount)?));
                }
            }
            if !volumes.is_empty() {
                cmd.arg("--label").arg(format!(
                    "io.enclo.instance-volumes={}",
                    serde_json::to_string(&volumes)?
                ));
            }
            let hostname = match &config.container.hostname {
                Some(hostname) => hostname.clone(),
                None => hostname::default_for(&self.name)?,
            };
            cmd.arg("--hostname").arg(hostname);
            if let Some(limit) = config.container.pids_limit {
                cmd.arg(format!("--pids-limit={limit}"));
            }
            cmd.arg("--tz")
                .arg(engine::timezone(config.container.timezone.as_deref()));
            if config.systemd.enabled {
                cmd.arg("--systemd=always");
            } else {
                cmd.args(["--init", "--systemd=false", "--stop-signal=SIGTERM"]);
            }
            self.feature_args(&config, engine_uid, &mut cmd)?;
            // Override image startup so the selected mode is unambiguous.
            cmd.args(["--entrypoint", "/bin/sh"]);
            if config.container.keep_groups {
                cmd.arg("--group-add=keep-groups");
            }
            for volume in &config.container.volumes {
                cmd.arg("--volume").arg(volume);
            }
            for env in &config.container.env {
                cmd.arg("--env").arg(env);
            }
            for device in &config.container.devices {
                cmd.arg("--device").arg(device);
            }
            cmd.arg(&config.container.image)
                .arg("/run/enclo-ssh/boot.sh");
            output(&mut cmd)
                .await
                .with_context(|| match config.ssh.host_port {
                    Some(port) => format!(
                        "start container with SSH on 127.0.0.1:{port}; the port must be available{}",
                        engine::run_failure_hint()
                    ),
                    None => format!(
                        "start container with an allocated SSH port{}",
                        engine::run_failure_hint()
                    ),
                })?;
        }
        let value = self
            .inspect()
            .await?
            .context("container disappeared during start")?;
        let endpoint = self.endpoint(&value)?;
        let id = &endpoint.container_id;
        if config.systemd.enabled {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
            loop {
                let result = output(podman().args([
                    "exec",
                    "--user=0",
                    id,
                    "systemctl",
                    "is-system-running",
                ]))
                .await;
                if result
                    .as_ref()
                    .is_ok_and(|v| String::from_utf8_lossy(v).trim() == "running")
                {
                    break;
                }
                // Degraded boot is usable when the system manager is responsive.
                if output(podman().args([
                    "exec",
                    "--user=0",
                    id,
                    "systemctl",
                    "show",
                    "--property=SystemState",
                    "--value",
                ]))
                .await
                .is_ok_and(|v| String::from_utf8_lossy(&v).trim() == "degraded")
                {
                    break;
                }
                ensure!(
                    tokio::time::Instant::now() < deadline,
                    "container did not boot systemd within 60 seconds; inspect it with Podman"
                );
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        } else {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
            loop {
                if output(podman().args([
                    "exec",
                    "--user=0",
                    id,
                    "test",
                    "-f",
                    "/run/enclo-ssh-prepared",
                ]))
                .await
                .is_ok()
                {
                    break;
                }
                ensure!(
                    self.status().await?.is_some_and(|e| e.running),
                    "SSH bootstrap exited; inspect podman logs for this container"
                );
                ensure!(
                    tokio::time::Instant::now() < deadline,
                    "SSH bootstrap timed out; inspect podman logs for this container"
                );
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        let uid = output(podman().args(["exec", "--user=0", id, "id", "-u", &config.ssh.user]))
            .await
            .context("SSH user must already exist in the image")?;
        ensure!(
            String::from_utf8_lossy(&uid).trim() == engine_uid.to_string(),
            "SSH user must have the Podman user's UID ({engine_uid}) for keep-id mounts; \
             build the image with that UID"
        );
        if config.systemd.enabled {
            output(podman().args(["exec", "--user=0", id, "ssh-keygen", "-A"]))
                .await
                .context("image must contain OpenSSH server and ssh-keygen")?;
            // The unit lives in the writable layer and starts at boot, so a
            // container created by an older enclo keeps an older unit until it
            // is rewritten here. Restart only when it changed; KillMode=process
            // keeps existing SSH sessions alive across the restart.
            let mut cmd = podman();
            cmd.args([
                "exec",
                "--interactive",
                "--user=0",
                id,
                "sh",
                "-c",
                "unit=/etc/systemd/system/enclo-sshd.service; new=$(cat); \
                 old=$(cat \"$unit\" 2>/dev/null) || old=; \
                 [ \"$old\" = \"$new\" ] || { printf '%s\\n' \"$new\" > \"$unit\" && echo changed; }",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
            let mut child = cmd.kill_on_drop(true).spawn()?;
            child
                .stdin
                .take()
                .unwrap()
                .write_all(sshd_unit().as_bytes())
                .await?;
            let result = tokio::time::timeout(Duration::from_secs(120), child.wait_with_output())
                .await
                .context("provisioning the SSH systemd unit timed out")??;
            ensure!(
                result.status.success(),
                "could not provision SSH systemd unit: {}",
                String::from_utf8_lossy(&result.stderr)
            );
            if String::from_utf8_lossy(&result.stdout).trim() == "changed" {
                output(podman().args(["exec", "--user=0", id, "systemctl", "daemon-reload"]))
                    .await?;
                output(podman().args([
                    "exec",
                    "--user=0",
                    id,
                    "systemctl",
                    "enable",
                    "enclo-sshd.service",
                ]))
                .await?;
                output(podman().args([
                    "exec",
                    "--user=0",
                    id,
                    "systemctl",
                    "restart",
                    "enclo-sshd.service",
                ]))
                .await?;
            } else {
                output(podman().args([
                    "exec",
                    "--user=0",
                    id,
                    "systemctl",
                    "enable",
                    "--now",
                    "enclo-sshd.service",
                ]))
                .await?;
            }
        }
        self.setup_nested(&config, engine_uid, id).await?;
        let host_key = output(podman().args([
            "exec",
            "--user=0",
            id,
            "cat",
            "/etc/ssh/ssh_host_ed25519_key.pub",
        ]))
        .await?;
        let host_key = String::from_utf8(host_key)?;
        let parts: Vec<_> = host_key.split_whitespace().collect();
        ensure!(
            parts.len() >= 2 && parts[0] == "ssh-ed25519",
            "invalid container host key"
        );
        let instance = self.state.join("instances").join(id);
        private_dir(&self.state.join("instances"))?;
        private_dir(&instance)?;
        self.initialize_instance_volumes(&config, &volumes, &value)
            .await?;
        self.initialize_container(&config, &value, false).await?;
        let known_hosts = instance.join("known_hosts");
        let pinned = format!("enclo-{id} {} {}\n", parts[0], parts[1]);
        if known_hosts.exists() {
            ensure!(fs::read_to_string(&known_hosts)? == pinned, "container host key changed for the same container ID; refusing to replace pinned trust");
        } else {
            atomic_write(&known_hosts, pinned)?;
        }
        atomic_write(instance.join("user"), &config.ssh.user)?;
        // Verify authentication before reporting readiness; never accept a key
        // obtained over the forwarded TCP port as the trust bootstrap.
        let mut profile = crate::connection::ConnectionProfile {
            target: crate::connection::Target {
                ssh: String::new(),
                host: Some(self.name.clone()),
                config: None,
            },
            forwards: vec![],
            session: Default::default(),
            services: Default::default(),
            local_desktop: None,
        };
        profile.target.ssh = format!("enclo-{id}");
        profile.target.config = Some(self.write_ssh_config(&endpoint)?.canonicalize()?);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        loop {
            if output(
                Command::new("ssh")
                    .arg("-F")
                    .arg(profile.target.config.as_ref().unwrap())
                    .args(["-S", "none", "-o", "ConnectTimeout=2", "-T", "-n"])
                    .arg(&profile.target.ssh)
                    .arg("true"),
            )
            .await
            .is_ok()
            {
                break;
            }
            ensure!(tokio::time::Instant::now() < deadline, "container SSH authentication failed; check the image's SSH user and container logs (enclo-sshd.service in systemd mode)");
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        if output(podman().args(["exec", "--user=0", id, "test", "-e", SSHD_PATH_SKIPPED]))
            .await
            .is_ok()
        {
            eprintln!(
                "Warning: host '{}' runs an sshd older than OpenSSH 7.8, which cannot set a session PATH; SSH commands use its default PATH, without ~/.local/bin, so the container client's programs must be called by full path",
                self.name
            );
        }
        self.refresh_export_trust(&endpoint)?;
        atomic_write(
            self.dir.join("endpoint.json"),
            serde_json::to_vec_pretty(&endpoint)?,
        )?;
        Ok(endpoint)
    }
    pub async fn resolve(&self, profile: &mut crate::connection::ConnectionProfile) -> Result<()> {
        // Never call this while holding the lifecycle lock: it waits for it.
        let _lock = self.lock_shared().await?;
        let endpoint = self
            .status()
            .await?
            .context("container does not exist; start it first")?;
        ensure!(endpoint.running, "container is stopped; start it first");
        crate::connection_runtime::prepare(&self.dir)?;
        let config = self.write_ssh_config(&endpoint)?;
        // Port mapping is stable for a Podman container ID. Re-creation gets a
        // new config and known-hosts file and cannot reuse an old endpoint.
        profile.target.ssh = format!("enclo-{}", endpoint.container_id);
        profile.target.config = Some(config.canonicalize()?);
        let value = self
            .inspect()
            .await?
            .context("container disappeared during resolution")?;
        if let Some(web) = &mut profile.services.web {
            if web.namespace.is_none() {
                web.namespace = Some(
                    value
                        .pointer("/Config/Hostname")
                        .and_then(|v| v.as_str())
                        .context("inspect running container hostname")?
                        .to_ascii_lowercase(),
                );
            }
        }
        self.resolve_features(&value, profile)?;
        Ok(())
    }
    fn migrate_identity(&self) -> Result<()> {
        let destination = self.state.join("client_ed25519");
        let legacy = self.dir.join("client_ed25519");
        if !destination.exists() && legacy.exists() {
            use std::os::unix::fs::MetadataExt;
            crate::connection_runtime::validate(&self.dir)?;
            let meta = fs::symlink_metadata(&legacy)?;
            ensure!(
                meta.is_file()
                    && meta.uid() == unsafe { libc::geteuid() }
                    && meta.mode() & 0o077 == 0,
                "legacy SSH key must be a private regular file owned by you"
            );
            atomic_write(destination, fs::read(legacy)?)?;
        }
        Ok(())
    }
    fn write_ssh_config(&self, endpoint: &Endpoint) -> Result<PathBuf> {
        let id = &endpoint.container_id;
        let port = endpoint.port.context("Podman did not publish SSH port")?;
        let text = self.ssh_stanza(endpoint, &format!("enclo-{id}"), false)?;
        let path = self.dir.join(format!("ssh_config-{id}-{port}"));
        atomic_write(&path, text)?;
        Ok(path)
    }
    fn ssh_stanza(&self, endpoint: &Endpoint, alias: &str, stable: bool) -> Result<String> {
        let id = &endpoint.container_id;
        let instance = self.state.join("instances").join(id);
        crate::connection_runtime::validate(&instance)
            .context("SSH trust state is missing; run enclo host start first")?;
        let known_hosts = instance.join("known_hosts");
        let key = self.state.join("client_ed25519");
        let user = fs::read_to_string(instance.join("user"))?;
        ensure!(
            !user.is_empty()
                && user
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b)),
            "invalid stored SSH user"
        );
        let port = endpoint.port.context("Podman did not publish SSH port")?;
        let (known_hosts, host_alias) = if stable {
            (self.state.join("known_hosts"), self.podman_name.clone())
        } else {
            (known_hosts, format!("enclo-{id}"))
        };
        let text = format!("Host {alias}\n HostName 127.0.0.1\n Port {port}\n User {user}\n IdentityFile {}\n IdentitiesOnly yes\n UserKnownHostsFile {}\n GlobalKnownHostsFile /dev/null\n HostKeyAlias {host_alias}\n StrictHostKeyChecking yes\n BatchMode yes\n", ssh_path(&key.canonicalize()?)?, ssh_path(&known_hosts.canonicalize()?)?);
        Ok(text)
    }
    pub async fn remove(&self, force: bool) -> Result<()> {
        let _lock = self.lock().await?;
        self.remove_locked(force).await
    }
    async fn remove_locked(&self, force: bool) -> Result<()> {
        if let Some(value) = self.inspect().await? {
            let endpoint = self.endpoint(&value)?;
            ensure!(!endpoint.running || force, "container is running; stop it first or use --force (disconnects sessions and discards the writable layer)");
            let mut cmd = podman();
            cmd.arg("rm");
            if force {
                cmd.arg("--force");
            }
            // Never pass --volumes: preserve named volumes and bind-mounted data.
            cmd.arg(&endpoint.container_id);
            output(&mut cmd).await?;
        }
        let _ = fs::remove_file(self.dir.join("endpoint.json"));
        Ok(())
    }
    pub async fn recreate(&self, force: bool) -> Result<Endpoint> {
        let config = self.config()?;
        let _lock = self.lock().await?;
        // Make the image available before discarding the existing writable layer.
        ensure_image(&config.container.image)
            .await
            .context("recreate requires the container image; build or pull it first (existing container retained)")?;
        self.migrate_identity()?;
        self.plan_instance_volumes(&config, None).await?;
        self.remove_locked(force).await?;
        self.start_locked(config).await
    }
    pub async fn stop(&self) -> Result<()> {
        let _lock = self.lock().await?;
        if let Some(value) = self.inspect().await? {
            let endpoint = self.endpoint(&value)?;
            if endpoint.running {
                output(podman().args(["stop", &endpoint.container_id])).await?;
            }
        }
        let _ = fs::remove_file(self.dir.join("endpoint.json"));
        Ok(())
    }
    /// Sessions that may be using this host, described for an error message.
    /// Stopping the machine kills them, so a non-forced stop refuses when any
    /// are listed. A session matches when its target is the internal alias,
    /// an alias exported for this host, or resolves (`ssh -G`, with the
    /// session's or its connection's OpenSSH config) to the host's published
    /// loopback SSH port. An owner that did not answer is listed unless its
    /// connection profile, found under `config_root`, clearly targets
    /// something else: its target cannot otherwise be ruled out.
    /// Whether an SSH target names this host: its internal alias, an exported
    /// alias, or anything OpenSSH resolves to its published loopback port.
    fn is_alias(&self, endpoint: &Endpoint, target: &str) -> bool {
        let internal = format!("enclo-{}", endpoint.container_id);
        let default = format!("enclo-{}", self.name);
        let host = target.rsplit('@').next().unwrap_or(target);
        target == internal
            || host.eq_ignore_ascii_case(&default)
            || self
                .exported_aliases()
                .iter()
                .any(|a| a.eq_ignore_ascii_case(host))
    }
    pub async fn uses_target(
        &self,
        endpoint: &Endpoint,
        target: &str,
        config: Option<&Path>,
    ) -> bool {
        self.is_alias(endpoint, target) || resolves_to_port(target, config, endpoint.port).await
    }
    pub async fn sessions_using(
        &self,
        endpoint: &Endpoint,
        listing: &crate::session_registry::Listing,
        config_root: &Path,
    ) -> Vec<String> {
        let is_alias = |target: &str| self.is_alias(endpoint, target);
        let profile = |connection: &str| {
            crate::connection::ConnectionProfile::load(
                &config_root
                    .join("connections")
                    .join(format!("{connection}.toml")),
            )
            .ok()
        };
        let mut found = Vec::new();
        for entry in &listing.sessions {
            let session = &entry.session;
            let uses = is_alias(&session.target) || {
                let config = session
                    .ssh_config
                    .clone()
                    .or_else(|| profile(&entry.connection).and_then(|p| p.target.config));
                resolves_to_port(&session.target, config.as_deref(), endpoint.port).await
            };
            if uses {
                found.push(format!(
                    "{}/{} (target {})",
                    entry.connection, session.id, session.target
                ));
            }
        }
        for entry in &listing.unreadable {
            let uses = match profile(&entry.connection) {
                None => true,
                Some(p) => {
                    p.target.host.as_deref() == Some(self.name.as_str())
                        || (p.target.host.is_none()
                            && (is_alias(&p.target.ssh)
                                || resolves_to_port(
                                    &p.target.ssh,
                                    p.target.config.as_deref(),
                                    endpoint.port,
                                )
                                .await))
                }
            };
            if uses {
                found.push(format!(
                    "{entry} (owner did not answer; it may use this host)"
                ));
            }
        }
        found
    }
    pub async fn list(config_root: &Path) -> Result<serde_json::Value> {
        let root = config_root.canonicalize()?;
        let scope = format!("{:x}", Sha256::digest(root.as_os_str().as_encoded_bytes()));
        let bytes = output(podman().args([
            "ps",
            "--all",
            "--filter",
            &format!("label=io.enclo.scope={scope}"),
            "--format=json",
        ]))
        .await?;
        Ok(serde_json::from_slice(&bytes)?)
    }
}
fn private_dir(path: &Path) -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    match fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => (),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e.into()),
    }
    crate::connection_runtime::validate(path)
}
async fn output(cmd: &mut Command) -> Result<Vec<u8>> {
    cmd.kill_on_drop(true).stdin(Stdio::null());
    let output = tokio::time::timeout(Duration::from_secs(120), cmd.output())
        .await
        .context("command timed out")??;
    if !output.status.success() {
        bail!(
            "command failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(output.stdout)
}
/// Whether OpenSSH resolves `target` to this machine's loopback `port`.
async fn resolves_to_port(target: &str, config: Option<&Path>, port: Option<u16>) -> bool {
    let Some(port) = port else { return false };
    if target.is_empty() || target.starts_with('-') {
        return false;
    }
    let mut cmd = Command::new("ssh");
    if let Some(config) = config {
        cmd.arg("-F").arg(config);
    }
    cmd.arg("-G").arg("--").arg(target);
    cmd.kill_on_drop(true)
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    let Ok(Ok(result)) = tokio::time::timeout(Duration::from_secs(5), cmd.output()).await else {
        return false;
    };
    if !result.status.success() {
        return false;
    }
    let text = String::from_utf8_lossy(&result.stdout);
    let value = |key: &str| {
        text.lines().find_map(|line| {
            let (name, value) = line.split_once(' ')?;
            (name == key).then(|| value.trim().to_owned())
        })
    };
    matches!(
        value("hostname").as_deref(),
        Some("127.0.0.1" | "localhost" | "::1")
    ) && value("port").and_then(|p| p.parse().ok()) == Some(port)
}
/// Pull the image when it is not present locally. `podman run` would pull it
/// implicitly, but under the normal command timeout and without progress, so
/// a large first pull looked like a hang and then failed.
async fn ensure_image(image: &str) -> Result<()> {
    let exists = tokio::time::timeout(
        Duration::from_secs(120),
        podman()
            .args(["image", "exists", image])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .kill_on_drop(true)
            .status(),
    )
    .await
    .context("checking for the container image timed out")??;
    match exists.code() {
        Some(0) => return Ok(()),
        Some(1) => (),
        _ => bail!("Podman could not check whether image {image} exists ({exists})"),
    }
    eprintln!("Pulling image {image}...");
    // No timeout: images can be large. Progress goes to stderr, and so does
    // the image ID Podman prints, so stdout stays machine-readable.
    let progress = std::io::stderr().as_fd().try_clone_to_owned()?;
    let status = podman()
        .args(["pull", image])
        .stdin(Stdio::null())
        .stdout(Stdio::from(progress))
        .kill_on_drop(true)
        .status()
        .await?;
    ensure!(
        status.success(),
        "could not pull image {image} ({status}); check the name and registry access, or build it locally"
    );
    Ok(())
}
fn ssh_path(path: &Path) -> Result<String> {
    let value = path.to_str().context("SSH paths must be UTF-8")?;
    ensure!(
        !value.chars().any(char::is_control),
        "SSH paths must not contain control characters"
    );
    Ok(format!(
        "\"{}\"",
        value
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%")
    ))
}

fn atomic_write(path: impl AsRef<Path>, bytes: impl AsRef<[u8]>) -> Result<()> {
    use rand_core::RngCore;
    use std::io::Write;
    let path = path.as_ref();
    let temporary = path.with_extension(format!("tmp-{:x}", rand_core::OsRng.next_u64()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)?;
    let result = (|| {
        file.write_all(bytes.as_ref())?;
        fs::rename(&temporary, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// Run the PATH script with a fake getent and an sshd that accepts SetEnv
    /// only when `setenv` is true. Returns the runtime config and whether the
    /// skip marker was left.
    fn runtime_config(passwd_line: &str, setenv: bool) -> (String, bool) {
        let dir = tempfile::tempdir().unwrap();
        let script = |name: &str, body: String| {
            let path = dir.path().join(name);
            fs::write(&path, body).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            path
        };
        script(
            "getent",
            format!("#!/bin/sh\n[ \"$1 $2\" = 'passwd tim' ] && printf '%s\\n' '{passwd_line}'\n"),
        );
        let sshd =
            script(
                "sshd",
                format!(
                "#!/bin/sh\n[ \"$1 $2\" = '-t -f' ] || exit 2\n{}\ngrep -q '^Port 22$' \"$3\"\n",
                if setenv { "" } else { "! grep -q '^SetEnv' \"$3\" || exit 1" }
            ),
            );
        let base = dir.path().join("base");
        fs::write(&base, sshd_config("tim")).unwrap();
        let output = dir.path().join("runtime");
        let skipped = dir.path().join("skipped");
        fs::write(&skipped, "").unwrap();
        let status = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(sshd_path_script(
                "tim",
                base.to_str().unwrap(),
                output.to_str().unwrap(),
                skipped.to_str().unwrap(),
                sshd.to_str().unwrap(),
            ))
            .env("PATH", format!("{}:/usr/bin:/bin", dir.path().display()))
            .status()
            .unwrap();
        assert!(status.success());
        let config = fs::read_to_string(output).unwrap();
        let config = config
            .strip_prefix(&sshd_config("tim"))
            .expect("runtime config starts with the base config")
            .to_owned();
        (config, skipped.exists())
    }

    #[test]
    fn sshd_sessions_put_the_users_local_bin_first_on_path() {
        assert!(!sshd_config("tim").contains("Include"));
        assert_eq!(
            runtime_config("tim:x:501:1000::/home/tim:/usr/bin/zsh", true),
            (
                "SetEnv \"PATH=/home/tim/.local/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin\"\n".into(),
                false
            )
        );
    }

    #[test]
    fn sshd_without_setenv_support_keeps_the_base_config_and_marks_it() {
        assert_eq!(
            runtime_config("tim:x:501:1000::/home/tim:/usr/bin/zsh", false),
            (String::new(), true)
        );
    }

    #[test]
    fn sshd_path_is_left_default_for_unknown_or_unusual_homes() {
        for line in [
            "",
            "tim:x:501:1000::/home/a \"b:/bin/sh",
            "tim:x:501:1000::relative:/bin/sh",
        ] {
            assert_eq!(runtime_config(line, true), (String::new(), false));
        }
    }

    #[test]
    fn sshd_runs_with_the_runtime_config_in_both_modes() {
        let unit = sshd_unit();
        assert!(unit.contains("ExecStartPre=/bin/sh /run/enclo-ssh/sshd-path.sh\n"));
        assert!(unit.contains("ExecStart=/usr/sbin/sshd -D -e -f /run/enclo-sshd_config\n"));
        let boot = Systemd::default().bootstrap();
        assert!(boot.contains("sh /run/enclo-ssh/sshd-path.sh\n"));
        assert!(boot.ends_with("exec /usr/sbin/sshd -D -e -f /run/enclo-sshd_config\n"));
    }
}
