---
name: enclo-web
description: Publish a development HTTP server on the Enclo host and manage its preview URL from the SSH target.
---

Start the app on target loopback and verify its actual port locally. To leave a preview available after your session exits, run `enclo web publish frontend --port 5173`. Report the printed URLs. The default prefers HTTPS when the host enables it. Pass `--scheme http` or `--scheme https` to select one, or repeat the flag to publish both on the same connection. If the dev server checks the Host header, allow that exact preview hostname.

Use `enclo web serve frontend --port 5173` when a process manager should own the preview. Keep the command running alongside the app. Terminating it releases the URL. Use `enclo web list` to see current owners and `enclo web unpublish frontend` to withdraw a persistent registration. Select a connection with `enclo --connection NAME web ...` when several are active.
