---
"@scp-dev/core": patch
"@scp-dev/cli": patch
---

A malformed objectives job no longer prevents the broker from replacing a queued call with the same client ID or checking whether an ask is waiting to register, and malformed objectives host records no longer make a session's endpoint merge fail on restart.
