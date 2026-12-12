# Secrets Service Configuration Reference

`enclo-secrets` is configured via a single TOML file referenced from the connection profile as `services.secrets.config`. The file has three top-level sections: `[store]`, `[secrets]`, and `[proxy]`.

---

## Overview

```toml
[store]
# Secret backend stack: route → route cache → confirm → backend

[secrets]
# Unix socket API: access control

[proxy]
# HTTPS MitM proxy: auth injection rules
```

At least one of `secrets.socket` or `proxy` must be enabled.

---

## SSH services and proxy startup

The connection supervisor owns the host `enclo-secrets` process and credential
providers. It establishes SSH forwarding and prepares connection-scoped settings
through the container client. Sessions wait for readiness before starting.

The secrets socket and proxy endpoints are exposed through SSH, not a legacy
Podman namespace frontend or secrets bind mount. Remote settings and CA files
live in a private generation directory and are selected by connection name.
Stopping services removes forwards and terminates the service process group;
independent shells and the machine remain running. Reload validates policy and
replaces the service generation; existing shells retain their original environment.

See [managed services in the SSH guide](ssh-environments.md#managed-secrets-and-proxy-services)
for client upload, proxy mode, remote ports, readiness, and cleanup behavior.
Standalone `enclo-secrets` flags remain available for manual deployments.

## `[store]`

Configures the layered secret fetching pipeline. Requests first resolve a route, then flow through that route's cache → global confirmation → backend.

### `[store.cache]`

Defines the default cache settings inherited by all routes. Optional; routes can also define both TTLs directly to enable caching without defaults.

```toml
[store.cache]
idle_ttl = "10m"
max_ttl  = "1h"
mlock    = false
```

| Field | Type | Description |
|---|---|---|
| `idle_ttl` | duration string | Time-to-live reset on each access. A secret not accessed for this duration is evicted. Examples: `"5m"`, `"1h"`, `"30s"`. |
| `max_ttl` | duration string | Hard ceiling. The secret is evicted after this duration regardless of access. |
| `mlock` | bool | When `true`, calls `mlock()` on the cache memory pages to prevent them from being swapped to disk. Requires sufficient `RLIMIT_MEMLOCK`. Default: `false`. |

Each route gets an independent cache, even when multiple routes inherit identical settings. Route-level fields override these defaults individually.

A backend may include an optional RFC 3339 `expiresAt` timestamp in a successful
response. The cache evicts at the earliest of the idle TTL, maximum TTL, and
that expiry minus a 60-second safety margin. Hits preserve the expiry and never
extend it. Entries already inside the margin are not cached; expired backend
credentials are rejected. Legacy responses without expiry use the configured
TTLs as before. Expiry metadata is also preserved on socket responses.

Codex reports the access token's JWT `exp`, aws-vault reports the credential
JSON's `Expiration`, and GitHub uses `tokenExpiresAt` from `gh auth status` when
available for the active host/account. GitHub refresh metadata and its token are
read from the same status snapshot; older CLI versions or unavailable status
fall back to `gh auth token` with configured TTLs. GitHub status lookup is bounded
to ten seconds. `pass` and macOS Keychain supply plain strings with no standard
expiry, so they retain configured TTLs; Enclo does not guess from their contents.


### `[store.confirm]`

Asks for user confirmation before releasing a secret. Optional; omit to allow all requests without prompting.

On Linux, uses `pinentry` (must be installed and configured). On macOS, shows a native dialog via `enclo-secret-approve-macos`.

```toml
[store.confirm]
enabled     = true
debounce_ms = 50
```

| Field | Type | Default | Description |
|---|---|---|---|
| `enabled` | bool | — | Whether confirmation is required |
| `debounce_ms` | integer | `50` | Requests arriving within this many milliseconds are batched into a single prompt |

After a dialog opens, another request for a secret already displayed in that dialog shares its result. Requests for different secrets never inherit that approval: they accumulate in a new debounce batch and are shown in a separate dialog after the active one closes.

Dialogs are shown one at a time. A pending batch holds at most 16 distinct secret names (and 256 waiting requests); further names are denied immediately until that dialog is answered. Secret names containing control characters (including newlines), or invisible or bidirectional formatting characters, are refused before any dialog is shown, both as sent and after percent-decoding, so a request cannot rewrite the dialog text. `enclo-secrets serve --approval-label NAME` adds the name of the requesting connection or instance to the dialog title.

### `[[store.routes]]`

Routes secret names to backend processes using wildcard patterns. Routes are evaluated in order; the first match wins.

```toml
[[store.routes]]
patterns = ["GITHUB_*", "NPM_TOKEN"]
backend  = "pass"
idle_ttl = "30m"
max_ttl  = "8h"

[[store.routes]]
patterns = ["AWS_CREDENTIALS"]
backend  = "aws-vault"
cache    = false
```

| Field | Type | Description |
|---|---|---|
| `patterns` | array of strings | Wildcard patterns matching secret names and, when present in the pattern, query parameters. `*` matches any sequence of characters. |
| `backend` | string | Name of the backend to use. Must match a `[[store.backends]]` entry. |
| `confirm` | bool | Set to `false` to skip the global confirmation prompt for this route only. Omitted or `true` follows `[store.confirm]`. Socket access restrictions still apply. |
| `cache` | bool | Set to `false` to disable caching for this route even when `[store.cache]` exists. Set to `true` to explicitly enable it. |
| `idle_ttl` | duration string | Overrides the default idle TTL for this route. |
| `max_ttl` | duration string | Overrides the default maximum TTL for this route. |
| `mlock` | bool | Overrides the default memory-locking setting for this route. |

If caching is enabled, the effective configuration must contain both TTLs. A route may inherit either field from `[store.cache]`. Without global defaults, it must define both itself. Cache hits bypass confirmation; set `cache = false` for secrets that must always be confirmed and fetched.

Route patterns without query parameters match every parameter variant of that secret. Add query constraints to select specific parameter values:

```toml
[[store.routes]]
patterns = ["AWS_CREDENTIALS?profile=production-*"]
backend  = "aws-vault"

[[store.routes]]
patterns = ["AWS_CREDENTIALS"] # fallback for every other profile
backend  = "aws-vault"
```

Parameter names match exactly and values support wildcard patterns. All parameters in a pattern must match, while their order and any extra request parameters do not matter. Names and values are URL-decoded before matching. Routes remain first-match-wins, so parameter-specific routes must appear before broader fallbacks.

### `[[store.backends]]`

Declares backend processes. A backend is an external binary named `enclo-secret-store-<name>` looked up on `$PATH`. Each backend communicates over stdin/stdout using the newline-delimited JSON protocol.

```toml
[[store.backends]]
name = "pass"

[[store.backends]]
name = "aws-vault"

[store.backends.env]
AWS_VAULT_BACKEND = "pass"
```

| Field | Type | Description |
|---|---|---|
| `name` | string | Backend identifier. The binary `enclo-secret-store-<name>` is run on demand. |
| `args` | array of strings | Additional command-line arguments passed to the backend. |
| `env` | table | Extra environment variables set when the backend process is spawned. |

Backends are started lazily and restarted automatically (up to 10 times per 60-second window) if they crash.

**Built-in backends:**

| Name | Binary | Secret format |
|---|---|---|
| `pass` | `enclo-secret-store-pass` | Secret name maps to a `pass` entry path |
| `aws-vault` | `enclo-secret-store-aws-vault` | `AWS_CREDENTIALS?profile=<profile>` |
| `github` | `enclo-secret-store-github` | `GITHUB_TOKEN` or `GH_TOKEN` from `gh auth token` |
| `codex` | `enclo-secret-store-codex` | `CODEX_CREDENTIALS`: proxy-only access token and account ID; `CODEX_ACCOUNT_ID`: non-secret identity for container setup |
| `keychain` | `enclo-secret-store-keychain` | macOS Keychain (service name = secret name) |

**Query parameters:** Secret names may include `?key=value` parameters (e.g. `AWS_CREDENTIALS?profile=prod`). The complete original name is forwarded to the backend. Parameter-less route patterns ignore the query string; route patterns containing query constraints match decoded parameter values as described above.

---

## `[secrets]`

Configures the Unix socket API. The socket path is managed by the enclo orchestrator and overridden via `--socket` when `enclo-secrets` is started; the `path` field here is rarely needed.

### `[secrets.socket]`

```toml
[secrets.socket]
enabled = true   # default
path    = ""     # optional override
```

| Field | Type | Default | Description |
|---|---|---|---|
| `enabled` | bool | `true` | Enable the Unix socket API |
| `path` | string | *(managed by enclo)* | Override the socket path. Leave empty when using the Enclo connection supervisor. |

The socket serves at most 64 connections at once; further clients wait until one closes. A request line may be at most 64 KiB; a longer line closes the connection. Requests for names that are empty, longer than 4096 bytes, or contain control or formatting characters receive `notFound` without reaching any backend.

### `[secrets.access]`

Controls which secrets can be fetched via the socket API. Entries use the same
syntax as route patterns: the secret name is wildcard-matched, and an entry
without a query ignores the request's query. An entry with query constraints,
such as `AWS_CREDENTIALS?profile=staging-readonly-*`, also requires every
constraint to match a decoded request parameter value.

```toml
[secrets.access]
mode  = "deny-all"
allow = ["GITHUB_*", "NPM_TOKEN"]
```

```toml
[secrets.access]
mode  = "allow-all"
deny  = ["INTERNAL_*"]
```

| Field | Type | Default | Description |
|---|---|---|---|
| `mode` | `"deny-all"` \| `"allow-all"` | `"deny-all"` | Base policy |
| `allow` | array of strings | `[]` | Patterns explicitly allowed. Only used in `deny-all` mode. |
| `deny` | array of strings | `[]` | Patterns explicitly denied. Applies in both modes. |

In `"deny-all"` mode, a secret must match at least one `allow` pattern and must not match any `deny` pattern.

In `"allow-all"` mode, a secret is permitted unless it matches a `deny` pattern. (The `allow` list has no effect in this mode.)

To limit which AWS profiles a container can request, list only constrained
entries. A bare `AWS_CREDENTIALS` entry alongside them still allows every profile.

```toml
[secrets.access]
mode  = "deny-all"
allow = ["AWS_CREDENTIALS?profile=staging-readonly-*"]
deny  = ["AWS_CREDENTIALS?profile=*admin*"]
```

A query constraint matches when any repeated value matches, so a deny entry
blocks a request that names a denied value anywhere. A request whose query
cannot be decoded matches no constrained `allow` entry and every constrained
`deny` entry. The aws-vault backend separately rejects names with more than one
`profile` parameter, so a request cannot pass an allow entry with one profile
and fetch another. Malformed entries are rejected when the configuration loads.

---

## `[proxy]`

An HTTP/HTTPS proxy that MitM-intercepts CONNECT tunnels, terminates TLS, and injects authorization headers into outbound requests. Optional; only needed if you want transparent auth injection.

### Basic configuration

```toml
[proxy]
enabled = true
listen  = "127.0.0.1:8080"

[proxy.tls]
ca_cert = "certs/ca.crt"
ca_key  = "certs/ca.key"
```

| Field | Type | Description |
|---|---|---|
| `enabled` | bool | Enable the proxy. Requires `listen` and `tls`. |
| `listen` | socket address | Address and port the proxy listens on. Example: `"127.0.0.1:8080"`. The port must be fixed (not `0`). `enclo-secrets serve --listen IP:PORT` overrides it. Ignored, and not required, when enclo starts the proxy: enclo passes a pre-bound socket on a free port via `--listen-fd`. |
| `allow_private_destinations` | bool | Default `false`. Allow upstream connections to non-public addresses (see below). |
| `private_destination_hosts` | list of strings | Default `[]`. Host patterns (same matching as rule domains) that may connect to non-public addresses while `allow_private_destinations` is `false`. |

### Destination policy

The proxy runs on the host, so by default it refuses to connect to addresses that are not on the public internet: loopback (`127.0.0.0/8`, `::1`), unspecified (`0.0.0.0`, `::`), private (`10/8`, `172.16/12`, `192.168/16`, `fc00::/7`), link-local (`169.254/16`, including cloud metadata endpoints, and `fe80::/10`), CGNAT (`100.64/10`), multicast, broadcast, and documentation, benchmarking and reserved ranges. IPv4 addresses embedded in IPv6 (`::ffff:a.b.c.d`, NAT64, 6to4) are checked as IPv4. Both plain HTTP requests and `CONNECT` tunnels are checked, and refused destinations receive `403 Forbidden`.

The check applies to the addresses the host name resolves to. The proxy resolves each destination once, drops refused addresses, and connects only to an address that passed the check, so a name cannot be re-resolved to a private address after the check (DNS rebinding). A name with both public and private addresses connects only to its public addresses.

To reach internal services through the proxy, list them explicitly:

```toml
[proxy]
private_destination_hosts = ["git.corp.example", "*.internal.example"]
```

or set `allow_private_destinations = true` to permit every destination.

### Request handling

Plain HTTP requests must use an absolute `http://` request URI. The destination, the rule match, and the connection all use the URI's authority; a `Host` header, if present, must name the same host and port (case-insensitively; port 80 is implied) or the request is rejected with `400 Bad Request`. Inside a `CONNECT` tunnel, the `Host` header (and any absolute-form request target) must likewise name the tunnel's host and port (port 443 is implied), so a credential cannot be routed to another virtual host on the same server.

Credentials are injected only into HTTPS requests inside a `CONNECT` tunnel whose upstream certificate the proxy has verified for that host. Plaintext HTTP requests are forwarded without any injected credential, for every auth type. Upstream and injection failures are logged locally; clients receive only a generic error such as `502 upstream connection failed` or `502 credential injection failed`.

### `[proxy.tls]`

The proxy generates a per-connection leaf certificate signed by this CA to terminate TLS. The connection supervisor prepares the CA certificate for connection-scoped client use; it does not modify system-wide trust.

Generate a local CA on the host:

```sh
enclo-secrets gen-ca
```

This creates `~/.config/enclo/certs/ca.crt` and `ca.key`, valid for ten years.
The private key is created with owner-only permissions. Existing files are never
overwritten. Use `--output-dir <directory>` to choose another destination.
Keep the private key on the host; only the certificate is mounted into containers.
The container image must provide `update-ca-trust` for automatic trust setup.
With the secrets config at `~/.config/enclo/secrets.toml`, use:

```toml
[proxy.tls]
ca_cert = "certs/ca.crt"
ca_key  = "certs/ca.key"
```

| Field | Type | Description |
|---|---|---|
| `ca_cert` | path | CA certificate (PEM). Relative paths are resolved from the config file's directory. |
| `ca_key` | path | CA private key (PEM). |

### `[proxy.auth]`

Optional basic authentication on the proxy itself. When set, clients must present these credentials in the `Proxy-Authorization` header. The connection supervisor generates an ephemeral password and passes it to `enclo-secrets` automatically, so this section is only needed for manual `enclo-secrets` invocations.

```toml
[proxy.auth]
username      = "enclo"
password_hash = "$argon2id$..."
```

| Field | Type | Description |
|---|---|---|
| `username` | string | Proxy username |
| `password_hash` | string | Argon2id hash of the password. Generate with: `enclo-secrets generate-basic-auth <username>` |

### `[[proxy.rules]]`

Rules controlling which authorization header is injected for outbound HTTPS requests. Rules are matched by the destination host using case-insensitive wildcard patterns; the first match wins.

```toml
[[proxy.rules]]
domain = "api.github.com"
auth   = { type = "bearer", secret = "GITHUB_TOKEN" }

[[proxy.rules]]
domain = "github.com"
auth   = { type = "basic", username = "git", secret = "GITHUB_TOKEN" }

[[proxy.rules]]
domain = "*.example.com"
auth   = { type = "header", name = "X-Api-Key", secret = "API_KEY" }
```

| Field | Type | Description |
|---|---|---|
| `domain` | string | Wildcard host pattern, matched case-insensitively. `*` matches any sequence of characters **including `.`**, and `?` matches one character: `*.example.com` matches `foo.example.com` and `foo.bar.example.com` but not `example.com`. Always put a `.` after a leading `*`: `*example.com` also matches `evilexample.com`, and a warning is logged at load for such patterns. |
| `auth` | auth config | The authorization to inject (see below). |

**Auth types:**

`bearer` — injects `Authorization: Bearer <secret_value>`:
```toml
auth = { type = "bearer", secret = "GITHUB_TOKEN" }
```

`basic` — injects `Authorization: Basic base64(<username>:<secret_value>)`:
```toml
auth = { type = "basic", username = "git", secret = "GITHUB_TOKEN" }
```

`header` — injects an arbitrary header:
```toml
auth = { type = "header", name = "X-Api-Key", secret = "API_KEY" }
```

After editing the policy, run `enclo connections reload NAME` on the host. The supervisor validates the configuration and reconnects the named connection’s services with the updated policy.

---

## In-container client config

The `enclo` in-container binary can be configured with named secret groups. The config lives at `$XDG_CONFIG_HOME/enclo/client.toml` (default: `~/.config/enclo/client.toml`) inside the container.

```toml
[groups]
dev_tools = ["GITHUB_TOKEN", "NPM_TOKEN"]
aws_prod  = ["AWS_CREDENTIALS?profile=prod"]
```

Groups are referenced with `--group` / `-g`:

```bash
enclo get --group dev_tools
enclo run --group dev_tools -- npm publish
enclo get --group aws_prod,dev_tools   # comma-separated
```

Explicit names are deduplicated against group members: if a name appears in both a positional argument and a group, it is fetched only once.

---

## Complete example

```toml
# secrets-config.toml

[store.cache]
idle_ttl = "10m" # defaults for routes without overrides
max_ttl  = "1h"

[store.confirm]
enabled     = true
debounce_ms = 50

[[store.routes]]
patterns = ["GITHUB_*", "NPM_*"]
backend  = "pass"

[[store.routes]]
patterns = ["AWS_CREDENTIALS"]
backend  = "aws-vault"

[[store.backends]]
name = "pass"

[[store.backends]]
name = "aws-vault"

[store.backends.env]
AWS_VAULT_BACKEND = "pass"

[secrets.access]
mode  = "deny-all"
allow = ["GITHUB_*", "NPM_TOKEN", "AWS_CREDENTIALS"]

[proxy]
enabled = true
listen  = "127.0.0.1:8080"

[proxy.tls]
ca_cert = "certs/ca.crt"
ca_key  = "certs/ca.key"

[[proxy.rules]]
domain = "api.github.com"
auth   = { type = "bearer", secret = "GITHUB_TOKEN" }

[[proxy.rules]]
domain = "github.com"
auth   = { type = "basic", username = "git", secret = "GITHUB_TOKEN" }
```

## Codex through the secrets proxy

On the host, run `enclo auth login codex` once to create a separate ChatGPT login
under `$XDG_DATA_HOME/enclo/codex` (default `~/.local/share/enclo/codex`). Install
the new `enclo-secret-store-codex` binary alongside the other backends. The host
must also have Codex available on the backend's `PATH`; for an npm/mise install,
include the directory containing both `codex` and `node` in `[store.backends.env]`.

Add the specific route **before** any catch-all route:

```toml
[[store.routes]]
patterns = ["CODEX_CREDENTIALS", "CODEX_ACCOUNT_ID"]
backend = "codex"
confirm = false
cache = true
idle_ttl = "1h"
max_ttl = "1h"

[[store.backends]]
name = "codex"

[[proxy.rules]]
domain = "chatgpt.com"
auth = { type = "codex", secret = "CODEX_CREDENTIALS" }
```

Allow `CODEX_ACCOUNT_ID` in `[secrets.access].allow`. It exposes only the account
identifier; keep `CODEX_CREDENTIALS` denied on the socket.

Inside the container, provision once after installing dotfiles:

```sh
enclo auth setup codex
enclo proxy -- codex
# Normal Codex arguments work:
enclo proxy -- codex exec "Explain this repository"
```

Codex may reuse a persistent app-server daemon. That daemon keeps the proxy
environment from when it started. If it was launched without Enclo's proxy,
starting a new TUI through the proxy can still fail during `account/read` with
`workspace routing discovery unauthorized (401)`. Inside the container, restart
it with the proxy environment, then launch the TUI:

```sh
enclo proxy -- codex app-server daemon restart
enclo proxy -- codex
```

Setup writes a private `auth.json` containing deliberately fake access/ID tokens
and the real account ID used for workspace discovery. It selects the native
OpenAI provider and file credential storage in `config.toml`, preserving other
settings. It refuses to overwrite a separate login. Repeat setup after changing
the host account. Local identity displays use a placeholder email. The fake tokens
cannot authenticate without the host proxy. Both HTTP and WebSocket upgrades
pass through the proxy.

The `codex` auth type replaces `Authorization` and `ChatGPT-Account-ID` together
from one credential response. Injection is restricted to HTTPS requests for
`chatgpt.com/backend-api/codex/` and GET requests to the native workspace discovery
and user settings endpoints (`/backend-api/wham/accounts/check` and
`/backend-api/wham/settings/user`); other hosts, plaintext requests, encoded paths
and paths with dot traversal segments never receive these credentials. It is
separate from API-key authentication to `api.openai.com`.

The backend keeps refresh tokens on the host. It returns only the current access
token and account ID and uses Codex app-server's `account/read` refresh flow when
the token expires within two minutes. All workspace providers and the login
command share a profile lock to serialize refresh/login operations. A failure
reports `enclo auth login codex` as the recovery action. The backend reports the
actual access-token expiry, so the cache can use the one-hour limits above while
evicting earlier when necessary. `CODEX_ACCOUNT_ID` has no token expiry and uses
the configured limits. Other routes retain their existing approval policy;
`confirm = false` avoids repeated Codex prompts without interfering with refresh.

Keep `CODEX_CREDENTIALS` out of `[secrets.access].allow` when it should be used
only by the proxy. Rebuild/install the host service, backend, and container client
together, then run `enclo connections restart NAME` and open a new session before using this auth type.
The CLI RPM supplies the container-side `codex` executable; it does not replace
the host-side Codex installation used for login and refresh.


## Backend expiry response

Backends can add an optional absolute expiry without changing the secret value:

```json
{"requestId": 1, "status": "ok", "value": "...", "expiresAt": "2030-01-01T00:00:00Z"}
```

Omit `expiresAt` when the provider cannot determine it. Use the earliest expiry
for a value containing multiple credentials. Backends must take the value and
expiry from the same credential snapshot. Invalid timestamps are protocol errors;
unknown fields remain compatible with older consumers. New clients accept old
responses with no timestamp. Rebuild the service and relevant backends together
to activate expiry-aware caching; an old service ignores this metadata.
