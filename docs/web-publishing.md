# Publish a development website on the host

Start the application on the SSH target's IPv4 or IPv6 loopback interface. From the target, register its port:

```console
$ enclo web publish frontend --port 5173
http://frontend.enclo-oak-default.localhost
```

Open the returned URL on the computer running Caddy. Browser traffic travels from Caddy through the connection's SSH master to `localhost:5173` on the target. For each new connection, the target SSH server resolves `localhost` and tries the available addresses until one accepts. Publishing registers the route even if the application has yet to start. Caddy forwards the browser's Host header and supports WebSocket upgrades for live reload. If the application validates hostnames, allow the exact published hostname.

If the browser reports a CORS error, run `curl --noproxy '*' -i URL` on the Caddy host using the published URL and failing path. A closed target port can produce an empty Caddy 502 response without an `Access-Control-Allow-Origin` header. Check the same path at `http://localhost:PORT` inside the target.

| Command on the target | Lifetime |
| --- | --- |
| `enclo web publish NAME --port PORT` | Returns the URL and exits. The supervisor owns the registration across shell exit and transport recovery to the same target. |
| `enclo web serve NAME --port PORT` | Prints the URL and waits. Exiting, killing the process, or losing the SSH transport releases the registration. A lost connection exits with an error so a process manager can restart the command. |
| `enclo web list` | Lists name, target port, ownership and URL for the selected connection. |
| `enclo web unpublish NAME` | Withdraws a persistent publication. Stop the owning process to withdraw a leased site. |

Repeating a persistent publication of the same name, port, and schemes returns the same URLs. To move it to another port, unpublish and then publish again. Another owner cannot replace an existing exact hostname. Stopping connection services withdraws both kinds of site. A fresh supervisor starts with an empty registry. While the supervisor remains running, Enclo restores persistent sites when services reconnect through session recovery or `enclo connections reload NAME`. Restarting the app on its original port requires no registration change.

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

Configure the connection profile on the host. Install `enclo-web` beside the selected target-compatible `enclo-container-client`. Both web and tunnel helpers are discovered there. Existing profiles may still override the web helper with `services.web.binary`. Relative file paths resolve against the profile directory.

```toml
[target]
host = "default"

[services]
client_binary = "/path/to/enclo-container-client"

[services.web]
server = "enclo"
admin = "127.0.0.1:2019"
http_port = 8080
# namespace = "team-dev"
# socket_directory = "/absolute/path/to/shared-upstreams"

[services.agent_skills]
enabled = true
```

The default host ports are 80 for HTTP and 443 for HTTPS. The admin endpoint defaults to `127.0.0.1:2019`. The supervisor reads the dedicated listener and routes through the admin API before opening SSH. It conditionally updates that server's routes when sites change. Keep the admin endpoint accessible only to trusted host processes. See the [Caddy admin API](https://caddyserver.com/docs/api).

Caddy running as the same user as Enclo can use the default private runtime directory. For a separate Caddy account, set `socket_directory` to an existing absolute directory owned by the Enclo user with a group shared with Caddy. On Linux, mode `2750` on that directory gives new upstream sockets the shared group. The supervisor sets socket mode `0660`. Caddy needs traversal on parent directories and access through any service sandbox. Only the data sockets belong in this directory. The private control socket stays in Enclo's runtime directory.

The host chooses the namespace from `services.web.namespace`, the assigned hostname of the running managed container, or the external connection profile name, in that order. External names are lowercased and underscores become hyphens. Site names can contain multiple lowercase DNS labels separated by dots. For example, `enclo web publish x.y --port 5173` in the `container-name` namespace publishes `x.y.container-name.localhost`. Each registration matches that exact hostname. Each label can be up to 63 characters and the full hostname up to 253. The target can publish only a port on its own loopback. The target user controls the registration socket, so processes running as that user share this capability.

On the target, `enclo --connection NAME web list` selects a connection explicitly. The launcher finds `enclo-web` in the selected connection's private generation and passes the remaining arguments through. Enabling agent skills installs the bundled `enclo-web` skill for the configured agents. Web publishing can run with secrets disabled. Existing `services.secrets.client_binary` profiles remain supported.

## HTTP and HTTPS previews

The host profile controls which schemes the target can publish. By default `allow_http = true` and `allow_https = false`. Enable HTTPS to make it the default choice. To require HTTPS for every publication, also set `allow_http = false`.

```toml
[services.web]
allow_https = true
http_server = "enclo"
https_server = "enclo-https"
# http_port = 8080
# https_port = 8443
# ca_certificate = "preview-root.pem"
```

For both schemes, configure two dedicated Caddy servers on distinct loopback ports. Set `automatic_https.disable = true` on the HTTP server so it serves HTTP directly. Configure certificate issuance and TLS on the HTTPS server and set `automatic_https.disable_redirects = true` so it does not claim the HTTP listener. Both servers need a routes array and a fallback route. The host-facing ports default to 80 and 443. The target application continues to speak HTTP on the port passed to `--port`.

With both schemes enabled, the HTTP server name defaults to `server` (itself defaulting to `enclo`), and the HTTPS name defaults to that base name plus `-https`. For one enabled scheme the server name defaults to `server`. Legacy single-scheme profiles using `scheme` and `public_port` remain supported. When migrating, replace `scheme` with the allow settings and set the scheme-specific ports.

```console
$ enclo web publish frontend --port 5173 --scheme http --scheme https
http://frontend.enclo-oak-default.localhost
https://frontend.enclo-oak-default.localhost
```

Both `publish` and `serve` print one URL by default, preferring HTTPS. Repeat `--scheme` for one URL per requested scheme in argument order. `--require-https` is shorthand for requesting HTTPS alone. Each HTTPS request verifies the exact hostname and certificate chain on the configured TLS listeners. Set `ca_certificate` to a PEM root bundle or use host trust. Browser trust is configured separately.

A disabled scheme fails the whole request. Republishing the same persistent name and target port can add schemes. A failed addition preserves the original URLs. List shows one row per URL. Unpublishing the site or ending its lease withdraws all its URLs.

## Verify the integration

Build the workspace with `cargo build --workspace`. Run `python3 scripts/smoke-web.py --image IMAGE --ssh-user USER --browser google-chrome` with a local rootless Podman image that supports Enclo SSH and includes Python 3. The test starts its own Caddy instance, container and temporary runtime. Omit the browser argument for terminal-only verification.
