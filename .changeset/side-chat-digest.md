---
"@scp-dev/broker": patch
"@scp-dev/cli": patch
"@scp-dev/core": patch
"@scp-dev/spec": patch
---

Seeded side chats missed the working agent's recent peek turns. When local peek access allows it, the launcher now includes up to ten redacted turns through the decision time, within an 8 KiB limit. For chats started by a hub or external provider, the machine operator must also set `SCP_OBJ_CHAT_REMOTE_PEEK=1` on the broker.
