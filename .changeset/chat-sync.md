---
"@scp-dev/hub": minor
"@scp-dev/spec": minor
"scp-relay": minor
---

A bridge could miss a side chat's end while disconnected. Bridges that negotiate `chat_sync` can now check launchers against the hub's committed chat state on reconnect. The hub reports a stop for 24 hours after a chat ends or fails.
