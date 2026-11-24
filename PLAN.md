# Plan: safebox — Modular Container Launcher

## Context

The current dev container setup is driven by a systemd `.container` unit file with hardcoded `ExecStartPre` hooks, volume mounts, and env vars. This is hard to compose across environments (Linux vs macOS) and requires editing raw INI syntax to change what gets passed in. The goal is a Rust program that models each concern (GPG, SSH, agent-vault, D-Bus proxy, NVIDIA, etc.) as a pluggable module, where each module declares what it needs to set up and what it produces (env vars, volume mounts, podman args), and the program orchestrates them before starting the container.

The program itself (`safebox`) is invoked by a systemd service, replacing `dev.container`. It starts its own child services (dbus-proxy, agent-vault), not relying on external systemd units for those.

---

## Project Location

`~/dev/safebox` — new standalone Rust project.

---

## Architecture

### Module Trait

Each capability is a module implementing:

```rust
#[async_trait]
pub trait Module: Send + Sync {
    fn name(&self) -> &str;
    fn dependencies(&self) -> &[&str] { &[] }
    fn supported_platforms(&self) -> &[Platform] { &[Platform::Linux, Platform::MacOs] }

    /// Run before container starts; returns what to inject.
    async fn setup(&self, ctx: &Context) -> Result<ModuleOutput>;

    /// Run after container exits.
    async fn teardown(&self, ctx: &Context) -> Result<()> { Ok(()) }
}
```

`ModuleOutput` collects everything a module contributes:

```rust
pub struct ModuleOutput {
    pub env_vars: Vec<(String, String)>,       // for `podman run --env`
    pub volumes: Vec<VolumeMount>,             // for `podman run --volume`
    pub podman_args: Vec<OsString>,            // raw extra args (e.g. --device=)
    pub exec_env_vars: Vec<(String, String)>,  // env vars for `podman exec` sessions
}
```

### Context

Passed to every module:

```rust
pub struct Context {
    pub user: String,
    pub uid: u32,
    pub home: PathBuf,
    pub runtime_dir: PathBuf,   // $XDG_RUNTIME_DIR
    pub config_dir: PathBuf,    // ~/.config
    pub platform: Platform,
    pub container_name: String,
}
```

### Orchestrator

- Reads the list of enabled modules from config
- Topologically sorts by `dependencies()`
- Calls `setup()` sequentially in order, accumulating `ModuleOutput`
- Builds the `podman run` command from combined outputs
- Starts the container, waits for exit
- Calls `teardown()` in reverse order on stop

---

## Modules

| Module | setup() does | teardown() | Produces |
|---|---|---|---|
| `PodmanSocket` | checks socket exists | — | volume: `%t/podman/podman.sock → /run/podman/podman.sock`, env: `CONTAINER_HOST` |
| `DockerSocket` | checks socket exists | — | volume: `/var/run/docker.sock → /var/run/docker.sock` |
| `AgentVault` | starts agent-vault container via podman, polls CA endpoint until ready, fetches CA cert, decrypts token credential, writes proxy env | stops container | volumes: CA cert; env: `HTTP_PROXY`, `HTTPS_PROXY` |
| `DbusProxy` | spawns `xdg-dbus-proxy` child process | kills child | volume: `%t/bus-dev-container`, env: `DBUS_SESSION_BUS_ADDRESS` |
| `GpgAgent` | `mkdir -p container-gnupg`, `chmod 700`, imports host public keys via `gpg --export \| GNUPGHOME=... gpg --import` | — | volume: `container-gnupg → ~/.gnupg` (contains `gpg.conf` with `no-autostart`), volume: `%t/gnupg/S.gpg-agent.extra → ~/.gnupg/S.gpg-agent` |
| `SshAgent` | checks GPG SSH socket exists | — | volume: `%t/gnupg/S.gpg-agent.ssh → /run/ssh-agent.sock`, env: `SSH_AUTH_SOCK` |
| `Nvidia` | checks device exists (Linux only) | — | podman arg: `--device=nvidia.com/gpu=all` |
| `ContainerIdentity` | writes `containerenv` file if missing | — | volume: `containerenv → /run/.containerenv` (ro) |

---

## TOML Config

`~/.config/safebox/dev.toml`:

```toml
[container]
name = "dev"
image = "localhost/dev-container:latest"
network = "host"
userns = "keep-id"
keep_groups = true
exec_shell = "zsh"

[modules]
enabled = [
  "podman_socket",
  "docker_socket",
  "agent_vault",
  "dbus_proxy",
  "gpg_agent",
  "ssh_agent",
  "nvidia",
  "container_identity",
]

[modules.agent_vault]
image = "docker.io/infisical/agent-vault"
url = "http://localhost:14321"
credential_name = "AGENT_VAULT_TOKEN"

[modules.gpg_agent]
gnupg_dir = "~/.config/containers/container-gnupg"

[modules.container_identity]
name = "dev"
containerenv_path = "~/.config/containers/containerenv"

[modules.dbus_proxy]
allowed_interfaces = ["org.freedesktop.portal.Desktop"]
```

---

## CLI

```
safebox start [--config <path>]   # orchestrate modules + start container (used by systemd)
safebox stop                       # stop container + teardown modules
safebox exec [-- <cmd>]            # exec into running container with correct env
safebox status                     # show container state + module status
```

---

## File Structure

```
safebox/
├── Cargo.toml
├── src/
│   ├── main.rs             # clap CLI
│   ├── config.rs           # serde TOML config types
│   ├── context.rs          # Context struct + platform detection
│   ├── module.rs           # Module trait, ModuleOutput, VolumeMount
│   ├── orchestrator.rs     # dependency sort, setup/teardown, podman command builder
│   ├── podman.rs           # thin podman CLI wrapper (run, exec, stop, wait)
│   └── modules/
│       ├── mod.rs          # module registry (name → Box<dyn Module>)
│       ├── agent_vault.rs
│       ├── container_identity.rs
│       ├── dbus_proxy.rs
│       ├── docker_socket.rs
│       ├── gpg_agent.rs
│       ├── nvidia.rs
│       ├── podman_socket.rs
│       └── ssh_agent.rs
```

### Key dependencies
- `tokio` (async runtime)
- `clap` (CLI)
- `serde` + `toml` (config)
- `async-trait` (module trait)
- `anyhow` (error handling)
- `tracing` + `tracing-subscriber` (logging)

---

## Systemd Integration

A new `safebox.service` (in `~/.config/systemd/user/`) replaces `dev.container`:

```ini
[Unit]
Description=Persistent rootless dev container
After=network-online.target gpg-agent.socket gpg-agent-ssh.socket podman.socket
Wants=network-online.target

[Service]
ExecStart=%h/.local/bin/safebox start
ExecStop=%h/.local/bin/safebox stop
Restart=on-failure
Type=simple

[Install]
WantedBy=default.target
```

The `.container` file in `~/.config/containers/systemd/` can be removed once this is working.

---

## Verification

1. `cargo build` succeeds
2. `safebox start` starts the container; `podman ps` shows it running
3. `safebox exec` drops into a zsh shell with correct `SSH_AUTH_SOCK`, `HTTP_PROXY`, `DBUS_SESSION_BUS_ADDRESS`
4. `pass show <key>` works inside the container (GPG agent forwarding)
5. `ssh-add -l` lists keys (SSH agent)
6. `gpg-connect-agent --no-autostart 'getinfo version' /bye` succeeds (no rogue agent in container)
7. `starship` prompt shows `⬢ [dev]`
8. `safebox stop` cleanly tears down dbus-proxy and agent-vault
