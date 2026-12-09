# enclo

SSH development environments with independent host, service, and session lifetimes.
Enclo manages rootless Podman hosts and connects to local or external machines over
OpenSSH. Optional services provide approved secret access, credential injection,
agent skills, and filtered desktop integration.

Host profiles describe images, mounts, persistent homes, systemd, GPUs, and nested
Podman. Connection profiles describe SSH targets, forwarding, sessions, and services.
There is no global Enclo daemon and no automatic repository configuration discovery.

## Quick start

Use an image with an SSH server and an existing non-root user. See
[examples/ssh-machine](examples/ssh-machine) for buildable examples.

`~/.config/enclo/hosts/dev.toml`:

```toml
[container]
image = "localhost/enclo-ssh-test:latest"

[ssh]
user = "developer"
```

`~/.config/enclo/connections/work.toml`:

```toml
[target]
host = "dev"
```

```sh
enclo host start dev
enclo session work
enclo status
enclo status --json
enclo connections stop work
enclo host stop dev
```

Sessions start services as needed; exiting a session leaves services and the host
running. Stopping services leaves independent sessions running. Use a
systemd-capable image and `[systemd] enabled = true` for machine-like service
management, particularly with nested Podman.

## Build and installation

Where Rust is available, build and install in one step:

```bash
mise run install
```

To build in your existing Linux development container and install on a Linux
host without Rust, with the checkout shared between them:

```bash
# Inside the container:
mise run build

# On the host, from the same checkout:
mise run install:prebuilt
```

`mise run build` builds the workspace in release mode into `target/release`.
`mise run install` runs `build` first, then installs those artifacts. `mise run install:prebuilt` only installs; it never builds or
invokes Cargo. Both check all required binaries exist before changing installed
files. Rust is supplied by the build environment, with no project-wide mise tool
declaration that would require it on the host.

The build container must use the host's CPU architecture and compatible system
libraries (using the same distro release is the simplest option). If the checkout
is not shared, copy the release artifacts into the host checkout's `target/release`
directory first.

Other development commands:

```bash
mise run test        # cargo test --workspace
mise run check       # cargo check --workspace
mise tasks           # list available tasks
```

The scripts also work without mise: `bash scripts/build.sh` and
`bash scripts/install.sh`. The root `./install.sh` is also an install-only entrypoint.
Build separately with `mise run build` before running them.

On macOS, the build script also compiles the Swift approval helper and uses Podman
to build Linux container helpers, staging them in `target/release/targets/TRIPLE`.
The installer copies these prebuilt artifacts: `enclo` to `~/.local/bin`, host
helpers to `~/.local/libexec/enclo`, and target builds to
`~/.local/share/enclo/targets`. Native macOS
artifacts must be built in a macOS build environment.

On macOS, local hosts run in a rootless `podman machine` VM; GPU and desktop
integration remain Linux-only. See [macOS](docs/ssh-environments.md#macos) for
image UIDs, shared paths, and helper binaries.

No host Enclo daemon, D-Bus activation service, or LaunchAgent is installed.
Before upgrading an older installation, follow the [migration guide](docs/migrate-ssh-profiles.md).

## Documentation

- [SSH environment guide](docs/ssh-environments.md): profiles, lifecycle, and examples.
- [Host commands](docs/commands.md): commands and aggregate status.
- [Migration guide](docs/migrate-ssh-profiles.md): moving from the removed module/daemon routes.
- [Secrets configuration](docs/secrets-configuration.md): approvals, stores, and proxy policy.
- For raw TCP on host localhost, set `[services.tunnel]` with `enabled = true` in a connection profile with a target client. From the target run `enclo tunnel start 8900 --host-port 9000`. Use `enclo tunnel list` to see the bound addresses and `enclo tunnel stop --host-port 9000` to release them.
- [Web publishing](docs/web-publishing.md) for host-local preview URLs and process-owned registrations.
- [Container commands](docs/container-commands.md): the separate in-container client.

The host `enclo` CLI and in-container `enclo-container-client` are separate programs;
the container client retains its own `run` and secret-fetching commands.
