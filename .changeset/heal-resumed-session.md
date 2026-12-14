---
"@scp-dev/cli": patch
---

After `claude --resume`, the next hook or MCP reconnect can reunite a Claude Code session split by a time zone change when both names have the same session id. A session that reuses another session’s process id can no longer take over that session’s name and inbox by rewriting its stored session id. Split sessions without session ids again show `online (turn, no MCP)`, and a replaced MCP endpoint no longer shows an inbox wake. Background sessions keep their new session id when they wake with a ticket or return to their named endpoint as a fork.
