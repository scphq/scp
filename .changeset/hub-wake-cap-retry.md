---
"@scp-dev/hub": patch
"@scp-dev/relay": patch
"@scp-dev/spec": patch
---

A machine waker call that only another account's per-hour wake caps refused is retried once the caps' windows reset, for a new message as for a queued one, as the native relay already did. The TypeScript hubs retried only a queued message's wake after a hold ended, so a hibernated agent that got one capped message and nothing after it slept with its mail until the next message. SPEC 19.3 states the retry for both.
