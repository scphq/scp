---
"@scp-dev/core": patch
"@scp-dev/broker": patch
"@scp-dev/cli": patch
---

Session repair now waits while a local Objectives ask targeting either endpoint is under review or on hold. After delivery, the original tool endpoint can still answer the ask even if the item has closed.
