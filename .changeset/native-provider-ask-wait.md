---
"@scp-dev/cli": patch
---

The native broker waits up to 250 ms for an Objectives provider to register a new ask or a released hold. Registration continues in the background, and the broker keeps replies queued until registration finishes.
