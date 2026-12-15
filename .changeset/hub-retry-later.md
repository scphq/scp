---
"@scp-dev/cli": patch
"@scp-dev/broker": patch
---

When a hub asks a bridge to try again later (1013), the broker waits at least 30 seconds before reconnecting and honors longer retry hints from that connection. Cloud status shows when it will try again. An explicit relink still connects immediately.
