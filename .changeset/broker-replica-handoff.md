---
"@scp-dev/cli": patch
---

The native broker sets up an off-lock listing more cheaply. The endpoint address map is shared copy-on-write instead of copied for every `list`, `peers` and `agents` call. A listing also yields once it releases the core lock, so the request waiting for the lock runs before the listing is built rather than after it.
