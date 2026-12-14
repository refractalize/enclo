# New Plan

- all comms mediated through SSH
- no mounts
- no wayland
- nvidia
- nested podman
- ssh forwarding
- secret proxy through ssh fowarding
- systemd
- aws proxy
- neovim ssh access

# Plan: download missing target client builds

Today a target whose architecture has no installed build fails at startup. Later,
fetch the missing build instead:

- Versioned cache: `targets/<enclo-version>/<triple>/` (or one cache directory
  with a version manifest), so builds from another enclo version are never used.
- Lookup order: builds installed with enclo, then the cache, then a download from
  the GitHub release for the exact `CARGO_PKG_VERSION`. Only tagged release
  builds download; development builds never do.
- Verify a checksum or signature before marking a download executable.
- Write atomically into a private 0700 cache directory, safe when two downloads
  run at once.
- Offline or failed downloads give a clear error naming the asset URL and the
  cache path.
- CI publishes every supported triple with checksums.

# Plan: one active connection per target

A target is a machine plus a remote user. Several profiles may point at the same
target, but only one connection runs there at a time. Connections to different
targets are unaffected. The aim is to remove complexity, not add it.

## Rule

- Starting a connection whose target already has an active connection is refused:
  "host dev is in use by connection `work` from <computer> since 10:42; use
  --replace to take it over."
- `--replace` works on `enclo connections start` and on `enclo session NAME`
  (which starts services implicitly). In an interactive terminal both prompt
  "replace it? [y/N]" instead of failing.
- Connections from other computers and other runtime directories count too.

## Claiming the target

- The service SSH connection runs a long-lived remote command (for example
  `enclo service-hold`) that takes an exclusive `flock` on
  `~/.local/state/enclo/owner.lock` and holds it until the transport ends. The
  kernel releases the lock however the connection ends, so there is no PID-file
  liveness. Two simultaneous starts cannot both win.
- The holder writes `~/.local/state/enclo/owner.json` (connection name, computer,
  start id, start time). It is used only for messages; the lock is the authority.
- Before connecting, check the supervisors on this computer for one serving the
  same target, for a fast, clear error. Identify targets by host name/container ID
  for local hosts, and by `ssh -G` user, hostname and port for external targets.
  The target-side lock catches anything this check misses.

## Replacing

- Owner on this computer: stop its supervisor through the normal stop path.
- Owner elsewhere: on the target, write an eviction marker naming the new owner,
  signal the old holder, remove the old service settings, then take the lock.
  The old supervisor sees its holder exit, reads the marker, and stops with
  "replaced by X" instead of reconnecting (otherwise the two would keep evicting
  each other).
- Sessions are never closed by either path. Stale claims left by dead network
  connections are cleared by `--replace`; local containers can also set sshd's
  `ClientAliveInterval` so dead clients are noticed sooner.

## Old shells and programs

- No attempt to keep them working across a takeover: the user restarts them.
  No shared proxy password and no stable path indirection.
- Docs say plainly: after a takeover, restart old shells and programs; they get
  the new connection's secrets policy.
- The one client change: when `active.json` exists, the client and shims use it
  instead of `ENCLO_SECRETS_SOCKET`/`ENCLO_PROXY` inherited from the shell, so
  `enclo` commands in an old shell reach the new connection.

## Removed

- `ENCLO_CONNECTION` and `--connection`: `env.sh` stops setting the variable, and
  the client ignores it if an old shell still has it.
- "multiple active connections" errors, and the shim choosing among connections
  (`select_for_shim`).
- `reconcile_shims` merging every connection's shims; the owner's list is the
  whole list.
- Cross-connection agent-skill ownership tracking.
- Per-connection settings directories (`connections/NAME/active.json`), replaced
  by a single `~/.local/state/enclo/active.json`. Old directories are removed on
  install.
- Proxy-port, desktop, web hostname and tunnel port conflict handling between
  connections on the same target, and the docs advice to choose another
  `remote_proxy_port` for simultaneous connections.
- `host restart`/`recreate` stop and restore at most one connection per target.
  (They still handle a list: one container can have connections for different
  remote users, and forward-only connections that don't claim it.)
- A leading `--connection NAME` is still accepted and ignored, so existing AWS
  `credential_process` lines keep working.

## Order

Steps 1–3 are done.

1. Target-side lock, `owner.json`, the local pre-check, and the refusal message.
2. `--replace`: local stop, eviction from other computers, and the evicted
   supervisor stopping instead of reconnecting. Interactive prompt.
3. Remove the multi-connection code from the client, shims and skills; move to
   the single `active.json` and clean up old files.
4. Docs (`ssh-environments.md`, `container-commands.md`, `architecture.md`) and
   tests, including takeover and eviction with the fake SSH harness.

Afterwards: make `host stop` detect plain SSH sessions too (not only
`enclo session` sessions in the registry).
