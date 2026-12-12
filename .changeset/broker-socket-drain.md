---
"@scp-dev/broker": patch
---

Clients could lose the end of a large reply when they finished sending requests, a newer session took over, or a request exceeded the line limit. When a client closes its sending side, the TypeScript broker allows up to two seconds for requests in progress, then up to two more seconds to send queued replies and final notices. The broker still runs complete requests it already read, even if the client crashed.

Long polls now stop when the client finishes sending or the broker starts closing the connection, leaving messages for the next reader. An interrupted `stop_wait` counts waiting messages without showing or holding them. A `stop_wait` with `wait_s: 0` still takes its messages as usual.

On filesystems that support hard links, closing the old listener leaves a replacement broker's socket in place. The broker binds directly on filesystems without hard links and clears leftover temporary sockets at startup. Shutdown cleanup continues even if the logger fails or stalls.
