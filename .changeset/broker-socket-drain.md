---
"@scp-dev/broker": patch
---

Clients could lose the end of a large reply when they finished sending requests, a newer session took over, or a request exceeded the line limit. When a client closes its sending side, the TypeScript broker allows up to two seconds for requests in progress, then up to two more seconds to send queued replies and final notices. The broker still runs complete requests it already read, even if the client crashed. Long polls return immediately at that point and leave new messages for the next reader.

On filesystems that support hard links, closing the old listener leaves a replacement broker's socket in place. The broker binds directly on filesystems without hard links and clears leftover temporary sockets at startup. Shutdown cleanup continues even if the logger fails or stalls.
