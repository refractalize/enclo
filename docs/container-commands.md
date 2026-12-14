# In-Container CLI Reference (`enclo`)

Inside the container, the `enclo` binary is the `enclo-container-client`. It provides commands for fetching secrets and running commands with secrets or proxy settings injected as environment variables.

Starting services for a connection that uses the target client (secrets, web publishing, tunnels, agent skills or shims) installs it at `~/.local/bin/enclo` on the SSH target. The client is the installed build matching the target's architecture (from `uname -m` on the target).

The client selects the only active connection automatically. Only one connection can be active on a target user at a time (see [One connection per target](ssh-environments.md#one-connection-per-target)). Targets that still have several, published by older enclo versions, can select one with `enclo --connection NAME COMMAND` or `ENCLO_CONNECTION`; the command-line option takes precedence.

Commands that accept `--socket` use `ENCLO_SECRETS_SOCKET` by default, falling back to `/run/enclo/secrets/secrets.sock`.

---

## `enclo web`

With web publishing enabled, use `enclo web publish NAME --port PORT` to leave a preview on the host, or `enclo web serve NAME --port PORT` to own it for the lifetime of the command. Both print the URL. See [web publishing](web-publishing.md) for listing, withdrawal and host configuration.

## `enclo get`

Fetch one or more secrets and print them to stdout.

```
enclo get [OPTIONS] [NAMES...]
```

At least one name or `--group` is required.

### Options

| Flag | Default | Description |
|---|---|---|
| `-s, --socket <PATH>` | Socket default above | Path to the `enclo-secrets` Unix socket |
| `-c, --config <PATH>` | `$XDG_CONFIG_HOME/enclo/client.toml` | Client config file (for group definitions) |
| `-g, --group <GROUP>` | — | Fetch all secrets in the named group. May be repeated or comma-separated. |
| `--env` | `false` | Print secrets as shell `export` statements instead of JSON |

### Output formats

**Default (JSON):**

```bash
$ enclo get GITHUB_TOKEN NPM_TOKEN
{"GITHUB_TOKEN":"ghp_abc123","NPM_TOKEN":"npm_xyz789"}
```

**Shell exports (`--env`):**

```bash
$ enclo get --env GITHUB_TOKEN
export GITHUB_TOKEN='ghp_abc123'
```

Suitable for use with `eval`:

```bash
eval "$(enclo get --env GITHUB_TOKEN NPM_TOKEN)"
```

### Examples

```bash
# Fetch a single secret as JSON
enclo get GITHUB_TOKEN

# Fetch multiple secrets
enclo get GITHUB_TOKEN NPM_TOKEN

# Fetch as shell exports
eval "$(enclo get --env GITHUB_TOKEN NPM_TOKEN)"

# Fetch a group defined in client.toml
enclo get --group dev_tools

# Combine a group with an explicit name
enclo get --group dev_tools EXTRA_TOKEN

# Fetch with AWS profile parameter
enclo get "AWS_CREDENTIALS?profile=prod"
```

---

## `enclo run`

Fetch secrets and execute a command with them set as environment variables.

```
enclo run [OPTIONS] [NAMES...] -- CMD [ARGS...]
```

The `--` separator is required. The command inherits the current environment with the fetched secrets added.

### Options

| Flag | Default | Description |
|---|---|---|
| `-s, --socket <PATH>` | Socket default above | Path to the `enclo-secrets` Unix socket |
| `-c, --config <PATH>` | `$XDG_CONFIG_HOME/enclo/client.toml` | Client config file |
| `-g, --group <GROUP>` | — | Fetch all secrets in the named group |

### Examples

```bash
# Run npm with a GitHub token
enclo run GITHUB_TOKEN -- npm publish

# Run with multiple secrets
enclo run GITHUB_TOKEN NPM_TOKEN -- npm publish

# Use a group
enclo run --group dev_tools -- make deploy

# Use an AWS profile secret
enclo run "AWS_CREDENTIALS?profile=prod" -- terraform apply
```

---

## `enclo proxy`

Run a command with `$HTTP_PROXY` and `$HTTPS_PROXY` set from `$ENCLO_PROXY`, or print the proxy env vars.

```
enclo proxy --env
enclo proxy -- CMD [ARGS...]
```

The connection’s secrets service supplies `ENCLO_PROXY` when the proxy is enabled. Its URL contains credentials for the current service generation.

### Options

| Flag | Description |
|---|---|
| `--env` | Print `HTTP_PROXY` and `HTTPS_PROXY` as shell `export` statements. Cannot be combined with a command. |

### Examples

```bash
# Run curl through the injecting proxy
enclo proxy -- curl https://api.github.com/user

# Run an arbitrary command with proxy env vars
enclo proxy -- git clone https://github.com/example/repo

# Print proxy settings for manual use
enclo proxy --env

# Set proxy for the current shell session
eval "$(enclo proxy --env)"

# Make a tool use the proxy without running it via enclo
HTTP_PROXY="$ENCLO_PROXY" HTTPS_PROXY="$ENCLO_PROXY" some-tool
```

Programs listed in a connection's `[services.shims]` run this way whenever they
are called by name. See [program shims](ssh-environments.md#program-shims).

---

## `enclo aws-credentials PROFILE [--socket PATH]`

Fetch AWS credentials for the named profile and write the provider’s `credential_process` JSON to stdout. For example, an AWS config on the target can select the `work` connection and the host’s `prod` credentials profile. Use the installed client’s absolute path for your target user.

```ini
[profile development]
credential_process = /home/developer/.local/bin/enclo --connection work aws-credentials prod
```

## Client config (`client.toml`)

Groups of secrets can be defined in the client config file at `$XDG_CONFIG_HOME/enclo/client.toml` (default: `~/.config/enclo/client.toml` inside the container).

```toml
[groups]
dev_tools = ["GITHUB_TOKEN", "NPM_TOKEN"]
aws_prod  = ["AWS_CREDENTIALS?profile=prod"]
```

Reference groups with `-g` / `--group`:

```bash
enclo get --group dev_tools
enclo run --group dev_tools,aws_prod -- make deploy
```

Deduplication is applied: if the same secret name appears in both a positional argument and a group, it is fetched only once.

---

## See also

- [Secrets configuration](secrets-configuration.md)
- [Managed secrets and proxy services](ssh-environments.md#managed-secrets-and-proxy-services)
- `man enclo-container`

## `enclo auth setup codex [--socket PATH]`

Install non-secret native Codex proxy credentials in `$CODEX_HOME` (default
`~/.codex`). Requires socket access to `CODEX_ACCOUNT_ID`. Preserves other Codex
settings and refuses to replace an existing real login. Then run
`enclo proxy -- codex`. See [Codex proxy setup](secrets-configuration.md#codex-through-the-secrets-proxy).
