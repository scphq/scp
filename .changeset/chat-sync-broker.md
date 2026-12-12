---
"@scp-dev/broker": minor
"@scp-dev/cli": minor
"@scp-dev/spec": minor
---

A side chat could keep working when its machine missed an end notification. With a hub that supports `chat_sync`, the broker now checks for missed stops when it reconnects. The launcher waits for confirmation before each turn and reply, and stops a running turn after a minute without confirmation.
