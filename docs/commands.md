# Host CLI reference

The host CLI uses the SSH backend exclusively. Run `enclo --help` or a subcommand's
`--help` for full options. Container-client commands are documented separately in
[container-commands.md](container-commands.md).

| Command | Purpose |
| --- | --- |
| `host start/status/list/stop/restart` | Manage local Podman hosts |
| `host remove/recreate` | Explicitly discard or replace a container writable layer |
| `host rename OLD NEW` | Rename a stopped host, copying its volumes and moving its identity |
| `host init/home-init/volume-init` | Initialize instances and persistent volumes |
| `host export` | Export SSH configuration |
| `connections start/run/status/list/stop/restart/reload` | Manage connection supervisors |
| `session NAME -- COMMAND` | Open a shell or execute a command over SSH |
| `web list [CONNECTION]` | List live publications in the selected runtime directory |
| `sessions list/stop` | Discover or terminate registered sessions |
| `auth login codex` | Manage dedicated host credentials |
| `status` | Read-only overview of running hosts, services, and sessions |

## Aggregate status

`enclo status` prints running hosts, service supervisors (including unhealthy ones),
secrets/desktop service state, and live session owners. `--json` returns `hosts`,
`services`, `sessions`, and `errors` arrays. Host entries retain Podman's JSON fields;
service entries include their connection name and supervisor details. Session entries
include connection, ID, owner PID, target, and start time.

Host discovery is scoped to `--config-dir` / `ENCLO_CONFIG_DIR`. Service and session
discovery uses `--runtime-dir` / `ENCLO_RUNTIME_DIR`, including external profile files
and sessions whose service supervisor has stopped. This is Enclo-owned process
status, not a listing of every process inside a container.

Queries never start a host or supervisor. A failed source leaves the other results
visible, adds an error, and returns exit code 1. Host queries time out after five
seconds; each service query times out after two seconds.

Global `--config-dir` and `--state-dir` options remain supported. See the
[SSH guide](ssh-environments.md) for configuration precedence and lifecycle details.
Legacy top-level lifecycle commands and `-C`, `-c`, and `-d` selectors have been
removed; see the [migration guide](migrate-ssh-profiles.md).
