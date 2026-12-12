---
"@scp-dev/broker": patch
"@scp-dev/mcp": patch
"scp-relay": patch
---

A stopping self-hosted Rust relay sends a socket nothing but the rollout notice and the close frame once a send to it timed out. A send that began just before the shutdown could time out inside the flush window, and the relay then sent a later frame after ones it had dropped: a bridge that read again acknowledged past deliveries it never got, and they were not replayed. The TypeScript MCP server's stop now closes a connection a stopping broker had refused a call over at once, instead of leaving it to its 5 s timer, so a process that hosts the server does not wait for it. The TypeScript broker's stop treats a link whose stop throws like one whose stop rejects: it is logged, and pending requests and queued output still get their time.
