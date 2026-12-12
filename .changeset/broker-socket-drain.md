---
"@scp-dev/broker": patch
---

Clients could lose the end of a large reply when they finished sending requests, a newer session took over, or a request exceeded the line limit. The TypeScript broker now gives readers up to two seconds to take queued replies and final notices. Closing the old listener leaves a replacement broker's socket in place, and shutdown cleanup continues even if the logger fails or stalls.
