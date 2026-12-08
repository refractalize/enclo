# Repository guidance

Enclo manages SSH development hosts, service connections, and independent sessions.
The legacy module runner, global daemon, and workspace discovery have been removed.
Do not reintroduce their CLI routes or host systemd/D-Bus/LaunchAgent activation.

## Commands

```sh
cargo check --workspace
cargo test --workspace
cargo build --release --workspace
cargo run -p enclo -- status
cargo run -p enclo -- host start dev
cargo run -p enclo -- session work
```

`mise run build` builds release artifacts; `mise run install:prebuilt` installs
prebuilt artifacts only. Neither installation nor ordinary tests should administer
existing user containers or service supervisors. Real-container smoke tests are
opt-in via `scripts/smoke-local-machine.py` and use isolated temporary resources.
Some integration tests require local sockets and are explicitly ignored by default.

## Architecture

- `enclo/src/local_container*`: local Podman host lifecycle, persistent volumes,
  SSH identities, systemd, nested Podman, and GPU/desktop configuration.
  `local_container/engine.rs` holds the platform split: Linux uses the local engine
  (`--remote=false`); macOS uses a rootless `podman machine` and its UID. GPU and
  desktop integration are Linux-only.
- `enclo/src/connection*`: OpenSSH transport, connection supervisors, host secrets,
  proxy and skill preparation, reload/restart, and independent shells.
- `enclo/src/session_registry.rs`: live session-owner sockets; no PID-file liveness.
- `enclo/src/status.rs`: read-only aggregate status with partial-error reporting.
- `enclo/src/lifecycle.rs`: independent machine/service/session lifetime contracts.
- `enclo/src/desktop.rs`, `wayland_security.rs`: scoped local desktop integration.
- `enclo-secrets`: secret approvals, routing, cache, and optional HTTP/HTTPS proxy.
- `enclo-secret-store-*`: subprocess providers using `enclo-backend-protocol`.
- `enclo-container-client`: separate in-container CLI, including `get`, `run`, and
  service installation. Its commands are distinct from the host CLI.
- `enclo-aws-credentials`: container credential helper.
- `enclo-secret-approve-macos`: native Swift approval dialog.

Host and connection profiles live in `hosts/NAME.toml` and `connections/NAME.toml`
under `--config-dir` / `ENCLO_CONFIG_DIR` / the XDG configuration directory.
Runtime ownership lives under `--runtime-dir` / `ENCLO_RUNTIME_DIR`; durable SSH
identity and initialization state use `--state-dir` / `ENCLO_STATE_DIR`.
Never infer that runtime files are durable, or stop sessions when stopping services.

Systemd inside a container is supported and distinct from the removed host daemon.
Use Podman's systemd-mode runtime mounts; warn for nested Podman without systemd.

See `docs/architecture.md`, `docs/configuration.md`, `docs/commands.md`, and
`docs/ssh-environments.md`. Legacy profile translation is documented separately in
`docs/migrate-ssh-profiles.md`.
