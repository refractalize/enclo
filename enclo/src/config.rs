use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub container: ContainerConfig,
    pub modules: ModulesConfig,
    #[serde(skip)]
    pub workspace: Option<crate::workspace::Workspace>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContainerConfig {
    #[serde(default)]
    pub name: String,
    pub image: String,
    /// Default destination for a workspace directory.
    pub directory: Option<String>,
    #[serde(default)]
    pub home: HomeConfig,
    /// Seconds to wait for Podman to report the container as running.
    #[serde(default = "default_startup_timeout_secs")]
    pub startup_timeout_secs: std::num::NonZeroU32,
    #[serde(default = "default_network")]
    pub network: String,
    /// Create a private bridge network derived from the instance identity.
    #[serde(default)]
    pub workspace_network: bool,
    #[serde(default = "default_userns")]
    pub userns: String,
    #[serde(default)]
    pub keep_groups: bool,
    #[serde(default = "default_exec_shell")]
    pub exec_shell: String,
    #[serde(default)]
    pub security_label_disable: bool,
    #[serde(default)]
    pub devices: Vec<String>,
    #[serde(default)]
    pub security_opts: Vec<String>,
    #[serde(default)]
    pub env: Vec<String>,
    /// Required commands run after container start, before home initialization.
    #[serde(default)]
    pub post_start: Vec<crate::module::PostStartCmd>,
    /// Additional volume mounts in `host:container[:options]` format.
    /// Supports %h (home dir) and %t (XDG_RUNTIME_DIR) specifiers.
    #[serde(default, deserialize_with = "enclo::volume_mapping::deserialize")]
    pub volumes: Vec<String>,
    /// Command to run as PID 1 in the container.
    /// Defaults to a shell that exits cleanly on SIGTERM.
    #[serde(default = "default_command")]
    pub command: Vec<String>,
    /// Working directory for `exec`. Supports %h and %t specifiers.
    /// Defaults to the current working directory on the host.
    pub exec_workdir: Option<String>,
    /// Timezone for the container. Accepts area-based names (e.g. Europe/London),
    /// GMT offsets, or `local` to mirror the host timezone. Maps to `podman run --tz`.
    pub tz: Option<String>,
    /// Maximum number of PIDs allowed in the container. Maps to
    /// `podman run --pids-limit`. Use -1 for unlimited.
    pub pids_limit: Option<i64>,
    /// Extra arguments passed verbatim to `podman exec` on every `enclo enter` / `enclo exec`.
    /// Useful for flags like `--detach-keys=""`.
    #[serde(default)]
    pub exec_args: Vec<String>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct HomeConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub init: HomeInitConfig,
    #[serde(skip)]
    pub command_after: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HomeInitConfig {
    pub command: Option<String>,
    #[serde(default = "default_init_timeout")]
    pub timeout_secs: std::num::NonZeroU32,
}
fn default_init_timeout() -> std::num::NonZeroU32 {
    std::num::NonZeroU32::new(600).unwrap()
}
impl Default for HomeInitConfig {
    fn default() -> Self {
        Self {
            command: None,
            timeout_secs: default_init_timeout(),
        }
    }
}

fn default_startup_timeout_secs() -> std::num::NonZeroU32 {
    std::num::NonZeroU32::new(60).unwrap()
}

fn default_network() -> String {
    "host".into()
}
pub(crate) fn default_command() -> Vec<String> {
    vec![
        "sh".into(),
        "-c".into(),
        "trap 'exit 0' TERM INT; while true; do sleep 1 & wait $!; done".into(),
    ]
}
fn default_userns() -> String {
    "keep-id".into()
}
fn default_exec_shell() -> String {
    "bash".into()
}

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct ModulesConfig {
    #[serde(default)]
    pub systemd: SystemdConfig,
    #[serde(default)]
    pub gpg_agent: GpgAgentConfig,
    #[serde(default)]
    pub ssh_agent: SshAgentConfig,
    #[serde(default)]
    pub dbus_proxy: DbusProxyConfig,
    #[serde(default)]
    pub docker_socket: DockerSocketConfig,
    #[serde(default)]
    pub podman_socket: PodmanSocketConfig,
    #[serde(default)]
    pub nested_podman: NestedPodmanConfig,
    #[serde(default)]
    pub nvidia: NvidiaConfig,
    #[serde(default)]
    pub secrets: SecretsConfig,
    #[serde(default)]
    pub aws_credentials: AwsCredentialsConfig,
    #[serde(default)]
    pub container_client: ContainerClientConfig,
    #[serde(default)]
    pub xdg_open: XdgOpenConfig,
    #[serde(default)]
    pub drm: DrmConfig,
    #[serde(default)]
    pub wayland: WaylandConfig,
    #[serde(default)]
    pub terminfo: TerminfoConfig,
}

#[derive(Debug, Deserialize, Default, Clone, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ProxyMode {
    /// Set $ENCLO_PROXY; traffic is only routed through the proxy when the
    /// user explicitly opts in.
    #[default]
    Explicit,
    /// Set $HTTP_PROXY/$HTTPS_PROXY directly so all HTTP traffic goes through
    /// the proxy automatically.
    Implicit,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct ContainerClientConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl Default for ContainerClientConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize, Default, Clone)]
#[serde(deny_unknown_fields)]
pub struct NvidiaConfig {
    #[serde(default)]
    pub enabled: bool,
}

#[derive(Debug, Deserialize, Default, Clone)]
#[serde(deny_unknown_fields)]
pub struct NestedPodmanConfig {
    #[serde(default)]
    pub enabled: bool,
}

#[derive(Debug, Deserialize, Default, Clone)]
#[serde(deny_unknown_fields)]
pub struct PodmanSocketConfig {
    #[serde(default)]
    pub enabled: bool,
    /// Overrides the default of $XDG_RUNTIME_DIR/podman/podman.sock
    pub socket_path: Option<String>,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct DockerSocketConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_docker_socket_path")]
    pub socket_path: String,
}

impl Default for DockerSocketConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            socket_path: default_docker_socket_path(),
        }
    }
}

fn default_docker_socket_path() -> String {
    "/var/run/docker.sock".into()
}

#[derive(Debug, Deserialize, Default, Clone)]
#[serde(deny_unknown_fields)]
pub struct GpgAgentConfig {
    #[serde(default)]
    pub enabled: bool,
}

#[derive(Debug, Deserialize, Default, Clone)]
#[serde(deny_unknown_fields)]
pub struct SshAgentConfig {
    #[serde(default)]
    pub enabled: bool,
    /// Which SSH agent backend to expose into the container.
    /// "gpg" (default) uses the GPG agent's SSH socket.
    /// "ssh" uses a regular ssh-agent socket.
    #[serde(default)]
    pub backend: SshBackend,
    /// Override the host socket path.
    /// gpg default: $XDG_RUNTIME_DIR/gnupg/S.gpg-agent.ssh
    /// ssh default: $SSH_AUTH_SOCK environment variable
    pub socket_path: Option<String>,
}

#[derive(Debug, Deserialize, Default, Clone)]
#[serde(rename_all = "lowercase")]
pub enum SshBackend {
    #[default]
    Gpg,
    Ssh,
}

#[derive(Debug, Deserialize, Default, Clone)]
#[serde(deny_unknown_fields)]
pub struct DbusProxyConfig {
    #[serde(default)]
    pub enabled: bool,
    /// Names granted TALK policy (--talk=NAME). Allows sending method calls and receiving broadcasts.
    #[serde(default = "default_dbus_interfaces")]
    pub allowed_interfaces: Vec<String>,
    /// Fine-grained call rules (--call=NAME=RULE). Format: "org.example.Name=method@/path".
    #[serde(default)]
    pub call_rules: Vec<String>,
    /// Fine-grained broadcast rules (--broadcast=NAME=RULE). Format: "org.example.Name=signal@/path".
    #[serde(default)]
    pub broadcast_rules: Vec<String>,
}

fn default_dbus_interfaces() -> Vec<String> {
    vec!["org.freedesktop.portal.Desktop".into()]
}

#[derive(Debug, Deserialize, Default, Clone)]
#[serde(deny_unknown_fields)]
pub struct SecretsConfig {
    #[serde(default)]
    pub enabled: bool,
    /// Path to the unified enclo-secrets config file.
    /// Defaults to ~/.config/enclo/secrets.toml.
    pub config: Option<String>,
    /// Controls how the proxy URL is exposed inside the container (if proxy is enabled in config).
    #[serde(default)]
    pub proxy_mode: ProxyMode,
    /// Socket path inside the container for the secrets bridge (macOS only).
    /// Defaults to /run/enclo/secrets/secrets.sock.
    pub bridge_socket_path: Option<String>,
}

#[derive(Debug, Deserialize, Default, Clone)]
#[serde(deny_unknown_fields)]
pub struct AwsCredentialsConfig {
    #[serde(default)]
    pub enabled: bool,
}

#[derive(Debug, Deserialize, Default, Clone)]
#[serde(deny_unknown_fields)]
pub struct XdgOpenConfig {
    #[serde(default)]
    pub enabled: bool,
}

#[derive(Debug, Deserialize, Default, Clone)]
#[serde(deny_unknown_fields)]
pub struct DrmConfig {
    #[serde(default)]
    pub enabled: bool,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct TerminfoConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl Default for TerminfoConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

#[derive(Debug, Deserialize, Default, Clone)]
#[serde(deny_unknown_fields)]
pub struct WaylandConfig {
    #[serde(default)]
    pub enabled: bool,
    /// Socket path inside the container. Defaults to /tmp/wayland-0.
    pub socket_path: Option<String>,
}

impl Config {
    pub fn load(path: &std::path::Path) -> anyhow::Result<Self> {
        if path.file_name().is_some_and(|n| n == ".enclo.toml") {
            return crate::workspace::load(path, false);
        }
        let content = std::fs::read_to_string(path)
            .map_err(|e| anyhow::anyhow!("failed to read config {}: {}", path.display(), e))?;
        let mut config: Config = toml::from_str(&content)
            .map_err(|e| anyhow::anyhow!("failed to parse config {}: {}", path.display(), e))?;
        if config.container.name.is_empty() {
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("default");
            config.container.name = format!("enclo-{stem}");
        }
        let base = path.parent().unwrap_or(std::path::Path::new("."));
        config.resolve_paths(base);
        Ok(config)
    }

    fn resolve_paths(&mut self, base: &std::path::Path) {
        for vol in &mut self.container.volumes {
            *vol = resolve_volume_host(base, vol);
        }
        if let Some(c) = &self.modules.secrets.config {
            let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
            self.modules.secrets.config = Some(resolve_str(base, home.as_deref(), c));
        }
    }
}

/// Resolves the host side of a `host:container[:opts]` volume string.
/// Named podman volumes (no `/`, no leading `.`) and specifiers (starting with `%`)
/// are left unchanged; everything else is treated as a host path.
fn resolve_volume_host(base: &std::path::Path, vol: &str) -> String {
    let mut parts = vol.splitn(3, ':');
    let host = parts.next().unwrap_or("");
    let rest: Vec<&str> = parts.collect();

    let resolved = if host.starts_with('%') || std::path::Path::new(host).is_absolute() {
        host.to_string()
    } else if host.contains('/') || host.starts_with('.') {
        base.join(host).to_string_lossy().into_owned()
    } else {
        // Plain name with no path separators — treat as a named podman volume.
        host.to_string()
    };

    if rest.is_empty() {
        resolved
    } else {
        format!("{}:{}", resolved, rest.join(":"))
    }
}

/// Resolves a string path against `base` unless it is absolute or a specifier.
/// A leading `~` expands to `home`.
fn resolve_str(base: &std::path::Path, home: Option<&std::path::Path>, s: &str) -> String {
    if let Some(home) = home {
        if s == "~" {
            return home.to_string_lossy().into_owned();
        }
        if let Some(rest) = s.strip_prefix("~/") {
            return home.join(rest).to_string_lossy().into_owned();
        }
    }
    if s.starts_with('%') || std::path::Path::new(s).is_absolute() {
        s.to_string()
    } else {
        base.join(s).to_string_lossy().into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mapped_volumes_require_source_and_destination() {
        for mapping in ["/data", "cache", ":/data", "cache:"] {
            let config = format!("[container]\nimage='test'\nvolumes=[{mapping:?}]\n[modules]\n");
            assert!(toml::from_str::<Config>(&config).is_err(), "{mapping}");
        }
        let config = "[container]\nimage='test'\nvolumes=['home:%h','/tmp/shared:/data:ro']\n[modules]\n";
        assert!(toml::from_str::<Config>(config).is_ok());
    }

    #[test]
    fn startup_timeout_default_and_override() {
        let default: ContainerConfig = toml::from_str("image = 'test'").unwrap();
        assert_eq!(default.startup_timeout_secs.get(), 60);
        let custom: ContainerConfig =
            toml::from_str("image = 'test'\nstartup_timeout_secs = 180").unwrap();
        assert_eq!(custom.startup_timeout_secs.get(), 180);
    }

    #[test]
    fn resolve_str_expands_tilde() {
        let base = std::path::Path::new("/cfg/hosts");
        let home = Some(std::path::Path::new("/home/user"));
        assert_eq!(
            resolve_str(base, home, "~/.config/enclo/secrets.toml"),
            "/home/user/.config/enclo/secrets.toml"
        );
        assert_eq!(resolve_str(base, home, "~"), "/home/user");
        assert_eq!(
            resolve_str(base, home, "secrets.toml"),
            "/cfg/hosts/secrets.toml"
        );
        assert_eq!(
            resolve_str(base, home, "/abs/secrets.toml"),
            "/abs/secrets.toml"
        );
        assert_eq!(
            resolve_str(base, home, "~other/secrets.toml"),
            "/cfg/hosts/~other/secrets.toml"
        );
        assert_eq!(
            resolve_str(base, None, "~/secrets.toml"),
            "/cfg/hosts/~/secrets.toml"
        );
    }

    #[test]
    fn startup_timeout_rejects_invalid_values() {
        for value in ["0", "-1", "1.5", "'60'", "4294967296"] {
            let error = toml::from_str::<ContainerConfig>(&format!(
                "image = 'test'\nstartup_timeout_secs = {value}"
            ))
            .unwrap_err();
            assert!(error.to_string().contains("startup_timeout_secs"));
        }
    }
}

#[derive(Debug, Deserialize, Default, Clone)]
#[serde(deny_unknown_fields)]
pub struct SystemdConfig {
    #[serde(default)]
    pub enabled: bool,
}
