---
"@scp-dev/core": patch
"@scp-dev/hub": patch
---

The hub's next-alarm check, which runs after every call, reads only the waking rows and the unread deliveries through two partial indexes, instead of walking every mirrored endpoint and every acked delivery; a watch's unread counts read only unread deliveries too.
