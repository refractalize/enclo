# Architecture

Enclo separates three lifetimes: hosts, connection services, and interactive or
command sessions. There is no global daemon and no module registry.

```mermaid
flowchart LR
  CLI[Host CLI] --> Hosts[Local Podman hosts]
  CLI --> Supervisor[Connection supervisor]
  CLI --> Sessions[Independent SSH sessions]
  Supervisor --> Transport[SSH service transport]
  Supervisor --> Secrets[Secrets and proxy processes]
  Supervisor --> Desktop[Optional desktop proxies]
  Transport --> Target[Local or external SSH target]
  Sessions --> Target
```

`local_container` creates rootless containers, provisions SSH, and owns persistent
identity and initialization state. Named and bind-mounted data survive recreation;
the writable layer does not. Optional container systemd manages in-container units
and enables Podman's temporary runtime mounts. External SSH machines are not owned
or stopped by Enclo.

Each connection supervisor owns its transport and shared host services. Secrets
requests retain approval and policy enforcement in `enclo-secrets`; OpenSSH carries
the configured forwards. Desktop integration can use local sockets where descriptor
passing requires them. A session ensures services are ready, then owns a separate
SSH process. Ending a session leaves the host and services running; stopping
services leaves existing sessions running. A connection that runs the target
client claims its target (a machine plus remote user) by holding a lock there for
the life of its transport, so only one such connection serves a target at a time.
Only the owner publishes settings on the target, in a single `active.json` that
the container client and shims prefer to any services a shell inherited.

Private local control sockets identify live supervisors and session owners.
`status` reads these registries and Podman's scoped host list without starting
anything. Durable state (SSH identity, initialization records) is separate from
runtime sockets. The generic lifecycle contracts and tests enforce ordering and
ownership across failures.

The host CLI and container client are separate binaries. The container client
installs connection-scoped environment, skills, and CA settings and exposes secret
fetching commands. Provider processes communicate with the secrets service using
`enclo-backend-protocol`; provider credentials remain subject to configured policy.

See the [SSH guide](ssh-environments.md) for lifecycle details and the
[migration guide](migrate-ssh-profiles.md) for removed routes.
