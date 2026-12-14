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

## Taking over a target

Only one connection that runs the target client can be active on a target (a
machine plus remote user); see
[One connection per target](ssh-environments.md#one-connection-per-target).
`connections start`, `connections run` and `session` accept `--replace` to take
the target over from the connection that owns it. Without `--replace`, an
interactive terminal asks `Replace it? [y/N]` instead of failing.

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
seconds; each service query times out after two seconds. A session owner that does
not answer within five seconds, or answers with invalid data, is reported as a
`sessions/CONNECTION/ID` error while the other sessions are still listed. `sessions
list` warns about such owners on stderr; `sessions stop --all` reports them as
failures.

## Host lifecycle

Lifecycle operations on one host (`start`, `stop`, `restart`, `recreate`, `remove`,
`rename`, `export`, `init`) are serialized by a lock in its persistent state
directory, shared across runtime directories. A second operation waits for the
first, printing `Waiting for another lifecycle operation on host 'NAME' to
finish...`, and gives up after 30 minutes. Connection services and sessions
resolving the host's SSH endpoint take the lock shared, so they wait for a host
start in progress instead of failing, and do not block each other.

The first `host start` pulls the image when it is not present locally, before
creating the container, showing Podman's progress on stderr; stdout carries only
the JSON result. `host recreate` does the same before removing the old container,
which is kept if the pull fails.

`host stop` and `host restart` refuse while sessions may be using the host, unless
`--force` is given. A session counts when its target is the host's internal alias,
an alias `host export --add` wrote for it (or the default `enclo-NAME`), or any
alias that OpenSSH resolves (`ssh -G`, with the connection's `[target] config`) to
the host's loopback SSH port. A session owner that does not answer is counted unless
its connection profile under the configuration directory targets another host; its
target cannot otherwise be ruled out. The error lists the sessions involved.

`host restart` and `host recreate` stop the connection services that use the host,
then restart them after the machine step. They are restarted even when that step
fails, as long as the host is running afterward; both failures are reported.

Global `--config-dir` and `--state-dir` options remain supported. See the
[SSH guide](ssh-environments.md) for configuration precedence and lifecycle details.
Legacy top-level lifecycle commands and `-C`, `-c`, and `-d` selectors have been
removed; see the [migration guide](migrate-ssh-profiles.md).
