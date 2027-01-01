---
"@scp-dev/cli": patch
---

A side chat now answers only from the session's own context. It no longer opens files or runs commands. Side chats work with Claude Code 2.1.337, Codex 0.177.1, OpenCode 1.18.34 and Pi 1.1.0 or later stable versions. For now, swarm refuses side chats when it cannot verify these limits. You can still send the agent a normal message.
