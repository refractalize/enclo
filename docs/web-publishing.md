# Publish a development website on the host

Start the application on the SSH target's IPv4 loopback interface. From the target, register its port:

```console
$ enclo web publish frontend --port 5173
http://frontend.enclo-oak-default.localhost
```

Open the returned URL on the computer running Caddy. Browser traffic travels from Caddy through the connection's SSH master to `127.0.0.1:5173` on the target. Caddy forwards the browser's Host header and supports WebSocket upgrades for live reload. If the application validates hostnames, allow the exact published hostname.

| Command on the target | Lifetime |
| --- | --- |
| `enclo web publish NAME --port PORT` | Returns the URL and exits. The supervisor owns the registration across shell exit and transport recovery to the same target. |
| `enclo web serve NAME --port PORT` | Prints the URL and waits. Exiting, killing the process, or losing the SSH transport releases the registration. A lost connection exits with an error so a process manager can restart the command. |
| `enclo web list` | Lists name, target port, ownership and URL for the selected connection. |
| `enclo web unpublish NAME` | Withdraws a persistent publication. Stop the owning process to withdraw a leased site. |

Publishing the same persistent name and port twice returns the same URL. To move it to another port, unpublish and then publish again. Another owner cannot replace an existing exact hostname. Stopping connection services withdraws both kinds of site. A fresh supervisor starts with an empty registry. While the supervisor remains running, Enclo restores persistent sites when services reconnect through session recovery or `enclo connections reload NAME`. Restarting the app on its original port requires no registration change.

The supervisor reconciles its routes after Caddy reloads. If Caddy is offline during shutdown, Enclo closes the data sockets and records the pending cleanup in the connection runtime directory. The next startup withdraws the stale routes before accepting new publications. Keep that runtime directory for recovery after a supervisor crash.

From the host, run `enclo web list` for all connections or `enclo web list default` for one connection. Each row shows the connection, site name, target port, lifetime and URL. Listing reads running registries in the selected runtime directory without starting a connection. Use `--runtime-dir PATH` to select another runtime.

## Host configuration

Supply an existing Caddy instance with a dedicated loopback HTTP server and a fallback route. This minimal native Caddy configuration uses port 8080. Incorporate the server into your existing configuration if Caddy already serves other sites.

```json
{
  "admin": { "listen": "127.0.0.1:2019" },
  "apps": {
    "http": {
      "servers": {
        "enclo": {
          "listen": ["127.0.0.1:8080"],
          "automatic_https": { "disable": true },
          "routes": [
            { "handle": [{ "handler": "static_response", "status_code": 404 }] }
          ]
        }
      }
    }
  }
}
```

Configure the connection profile on the host. Both binary paths point to executables built for the target OS and architecture. Relative paths resolve against the profile's directory.

```toml
[target]
host = "default"

[services]
client_binary = "/path/to/enclo-container-client"

[services.web]
binary = "/path/to/enclo-web"
server = "enclo"
admin = "127.0.0.1:2019"
public_port = 8080
# namespace = "team-dev"
# socket_directory = "/absolute/path/to/shared-upstreams"

[services.agent_skills]
enabled = true
```

Use port 80 in the Caddy listener and `public_port` to obtain URLs without an explicit port. `admin` defaults to `127.0.0.1:2019` and `public_port` defaults to 80. The supervisor reads the dedicated listener and routes through the admin API before opening SSH. It conditionally updates that server's routes when sites change. Keep the admin endpoint accessible only to trusted host processes. See the [Caddy admin API](https://caddyserver.com/docs/api).

Caddy running as the same user as Enclo can use the default private runtime directory. For a separate Caddy account, set `socket_directory` to an existing absolute directory owned by the Enclo user with a group shared with Caddy. On Linux, mode `2750` on that directory gives new upstream sockets the shared group. The supervisor sets socket mode `0660`. Caddy needs traversal on parent directories and access through any service sandbox. Only the data sockets belong in this directory. The private control socket stays in Enclo's runtime directory.

The host chooses the namespace from `services.web.namespace`, the assigned hostname of the running managed container, or the external connection profile name, in that order. External names are lowercased and underscores become hyphens. Site names can contain multiple lowercase DNS labels separated by dots. For example, `enclo web publish x.y --port 5173` in the `container-name` namespace publishes `x.y.container-name.localhost`. Each registration matches that exact hostname. Each label can be up to 63 characters and the full hostname up to 253. The target can publish only a port on its own loopback. The target user controls the registration socket, so processes running as that user share this capability.

On the target, `enclo --connection NAME web list` selects a connection explicitly. The launcher finds `enclo-web` in the selected connection's private generation and passes the remaining arguments through. Enabling agent skills installs the bundled `enclo-web` skill for the configured agents. Web publishing can run with secrets disabled. Existing `services.secrets.client_binary` profiles remain supported.

## Verify the integration

Build the workspace with `cargo build --workspace`. Run `python3 scripts/smoke-web.py --image IMAGE --ssh-user USER --browser google-chrome` with a local rootless Podman image that supports Enclo SSH and includes Python 3. The test starts its own Caddy instance, container and temporary runtime. Omit the browser argument for terminal-only verification.
