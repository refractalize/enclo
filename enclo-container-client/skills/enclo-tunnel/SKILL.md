---
name: enclo-tunnel
description: Expose a target TCP port on the Enclo host’s loopback interfaces.
---

From the target, run `enclo tunnel start PORT` and report the printed host endpoint. Add `--host-port HOST_PORT` to remap the port. The target application can start before or after the tunnel.

Use `enclo tunnel serve PORT` when a foreground process should own the listener. Terminating it releases the port. Use `enclo tunnel list` to inspect endpoints and `enclo tunnel stop --host-port HOST_PORT` to release a persistent tunnel. Select a connection with `enclo --connection NAME tunnel ...` when several are active.
