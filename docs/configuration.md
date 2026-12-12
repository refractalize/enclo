# Configuration

Enclo reads explicit central host and connection profiles. It does not discover
repository-local `.enclo.toml` files or accept the old `[modules]` schema.

| Purpose | Location |
| --- | --- |
| Local Podman host | `hosts/NAME.toml` under the configuration root |
| SSH connection and services | `connections/NAME.toml`, or `--profile FILE` |
| Secrets policy | File referenced by the connection's secrets service |
| Persistent SSH/initialization state | State root, separate from disposable runtime |
| Supervisor/session ownership | Runtime root |

Configuration-root precedence is `--config-dir`, nonempty `ENCLO_CONFIG_DIR`,
`$XDG_CONFIG_HOME/enclo`, then `~/.config/enclo`. State uses `--state-dir`,
`ENCLO_STATE_DIR`, then `$XDG_STATE_HOME/enclo` or `~/.local/state/enclo`.
Runtime uses `--runtime-dir`, `ENCLO_RUNTIME_DIR`, then `$XDG_RUNTIME_DIR/enclo`
(or a private fallback: the temporary directory on Linux, `$XDG_STATE_HOME/enclo/run`
or `~/.local/state/enclo/run` on macOS). These overrides name application roots.

A minimal host profile:

```toml
[container]
image = "localhost/enclo-ssh-test:latest"

[ssh]
user = "developer"
```

The image needs an OpenSSH server; OpenSSH 7.8 or later also gets `~/.local/bin` on
the session PATH. When the image is not present locally, the first `host start`
pulls it, with progress on stderr.

A connection profile:

```toml
[target]
host = "dev"
```

For an external machine, use `[target] ssh = "my-ssh-alias"` instead of `host`.
Connection services that run the target client use the installed build for the
target's architecture; `[services] client_binary = "PATH"` overrides it. Tunnels
(`[services.tunnel]`) can restrict the host ports a target may bind with
`host_ports = ["8000-8999", 3000]`; privileged ports and the Caddy admin port are
always refused. See the [SSH guide](ssh-environments.md#tunnels).
Use a systemd-capable image and `[systemd] enabled = true` for multi-service
containers and nested Podman. Enclo warns when nested Podman is enabled without
systemd; it does not add its own runtime tmpfs mount.

The [SSH environment guide](ssh-environments.md) is the detailed schema reference
for container options, systemd masks, nested Podman, GPU/desktop integration,
instance volumes, initialization, session environment, and connection services.
See [secrets configuration](secrets-configuration.md) for approvals and proxy policy,
and [migration](migrate-ssh-profiles.md) for translating older profiles.
