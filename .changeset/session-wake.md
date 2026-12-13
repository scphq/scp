---
"@scp-dev/cli": patch
"@scp-dev/core": patch
"@scp-dev/broker": patch
"@scp-dev/hub": patch
"@scp-dev/mcp": patch
"@scp-dev/spec": patch
---

Claude Code sessions keep their address and inbox wake across broker restarts. After repair, messages sent to the former address also reach the session.
