---
"@scp-dev/cli": patch
"@scp-dev/spec": patch
---

Long side chats could lose earlier exchanges when each question rebuilt the prompt. Codex, Grok and Muse now resume the chat's own session when available. If a resume fails, the next question uses the original seed and recent turns. Reconnecting to send a reply never runs the question twice.
