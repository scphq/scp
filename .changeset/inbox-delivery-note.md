---
"@scp-dev/core": patch
"@scp-dev/broker": patch
"@scp-dev/mcp": patch
"@scp-dev/cli": patch
---

`status` and `relay_list` now flag a local agent whose mail nothing will push: `no_push` when no waker, wake or connection will show new mail before its next prompt, `possible_split` when its hook and its MCP server look like two halves of one session, and `unattended` when unread mail waits on a session no hook has owned for over an hour. Each note names the manual remedy. The native broker now counts a stopped hook as wakeable only when the stopping endpoint has a live waker of its own, as the TypeScript broker does.
