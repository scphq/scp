---
"@scp-dev/broker": patch
---

Clients could lose the end of a large reply when they finished sending requests, a newer session took over, or a request exceeded the line limit. When a client closes its sending side, the TypeScript broker allows up to two seconds to finish complete requests it already read, including a `stop_wait` with `wait_s: 0`, then up to two more seconds to send queued replies and final notices.

Long polls now stop when the client finishes sending or the broker starts closing the connection. An interrupted `stop_wait` counts waiting messages without showing or holding them. Once the broker starts closing a connection, it skips requests still waiting to run so they cannot hold messages the next reader needs.

On filesystems that support hard links, closing the old listener leaves a replacement broker's socket in place. The broker binds directly on filesystems without hard links. Startup cleanup now removes only sockets matching the broker's temporary `.scp-` naming pattern. Shutdown cleanup continues even if the logger fails or stalls.
