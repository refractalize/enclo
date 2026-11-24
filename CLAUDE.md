# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Commands

```bash
# Build everything
cargo build

# Build a specific crate
cargo build -p enclo

# Run tests
cargo test

# Run tests for a specific crate
cargo test -p enclo-secret-store

# Run a specific test
cargo test -p enclo-secret-store test_name

# Check without building
cargo check

# Lint
cargo clippy

# Run the main daemon (requires config at ~/.config/enclo/dev.toml)
cargo run -p enclo -- serve

# Run a container directly (blocking)
cargo run -p enclo -- run dev
```

## Architecture

This is a Cargo workspace of several binaries that together form a rootless container launcher and security toolchain.

### Workspace crates

| Crate | Binary | Role |
|---|---|---|
| `enclo` | `enclo` | Main orchestrator — manages container lifecycle and modules |
| `enclo-secrets` | `enclo-secrets` | Full secret service: Unix socket API, optional MitM HTTPS proxy, TLS, store stack |
| `enclo-backend-protocol` | (library) | Shared length-prefixed JSON codec and client/server protocol for backend processes |
| `enclo-secret-store-pass` | `enclo-secret-store-pass` | Backend: fetches secrets from `pass` |
| `enclo-secret-store-aws-vault` | `enclo-secret-store-aws-vault` | Backend: fetches secrets from `aws-vault` |
| `enclo-secret-store-keychain` | `enclo-secret-store-keychain` | Backend: fetches secrets from macOS Keychain |
| `enclo-aws-credentials` | `enclo-aws-credentials` | In-container helper to serve AWS credentials |
| `enclo-container-client` | `enclo` (in-container) | In-container CLI: `get`, `run`, `proxy` subcommands |
| `enclo-container-bridge` | `enclo-container-bridge` | macOS bridge: tunnels the secrets socket over `podman exec` into the container |
| `enclo-secret-approve-macos` | `enclo-secret-approve-macos` | macOS Swift helper: shows a native approval dialog for secret access |

### Main orchestrator (`enclo`)

`enclo serve` runs a daemon that manages container instances. On Linux it uses D-Bus (`org.enclo.Manager`); on macOS it listens on a Unix socket (`$XDG_RUNTIME_DIR/enclo/daemon.sock`). Each container config lives at `~/.config/enclo/containers/<NAME>.toml` (see `default.toml.example`).

The **Module trait** (`enclo/src/module.rs`) is the core abstraction. Each module implements `setup()` which returns `ModuleOutput` (env vars, volume mounts, raw podman args, post-start commands). Modules are registered in `enclo/src/modules/mod.rs` and topologically sorted by the **Orchestrator** (`orchestrator.rs`) before container start.

`Context` (`context.rs`) carries per-container runtime state: home, UID, `$XDG_RUNTIME_DIR`, and `enclo_dir` (`$XDG_RUNTIME_DIR/enclo/<name>/`). Modules use `ctx.module_dir("name")` for per-module temp state.

### Secret store pipeline

Secrets flow through a layered stack inside `enclo-secrets/src/store/`:

```
client request
  → StoreStack::get()
    → Cache (optional, in-memory, mlock-able)
    → Confirm (optional, debounced — uses pinentry on Linux, native dialog via enclo-secret-approve-macos on macOS)
    → Router (wildcard pattern → backend name)
      → BackendClient → subprocess (pass, aws-vault, keychain, …)
```

Backend processes communicate over stdin/stdout using the length-prefixed JSON protocol in `enclo-backend-protocol`. A backend just needs to implement `server::run(handler)`. The `BackendClient` handles auto-restart (up to 10 restarts per 60s window). Backend binaries are looked up by name (`enclo-secret-store-<name>`) on `PATH`.

Secret names support query-string parameters (`SECRET_NAME?param1=value1`). The Router strips the query string for pattern matching but forwards the full name to the backend.

### Proxy (`enclo-proxy`)

An HTTP/HTTPS proxy that MitM-intercepts CONNECT tunnels (TLS termination with a local CA), then injects `Authorization` headers into outbound requests based on the secret store. Reloads config on SIGHUP.

### Install scripts

Each crate has an `install.sh` that copies the compiled binary to `~/.local/bin/`. The root `install.sh` installs all of them.

### Systemd

`systemd/enclo.service` — user service for the D-Bus daemon.
`systemd/org.enclo.service` — D-Bus activation service.

### Config path conventions

- Main container config: `~/.config/enclo/containers/<name>.toml`
- Proxy config: `~/.config/enclo-proxy/config.toml`
- Secrets config: typically referenced by path from the container config; no fixed location
- Runtime state: `$XDG_RUNTIME_DIR/enclo/<container-name>/` (the `enclo_dir` in `Context`)
