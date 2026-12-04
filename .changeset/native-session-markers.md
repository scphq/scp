---
"@scp-dev/cli": patch
---

The native broker writes the session marker after a join, rename, rehome, hand-off, relink and leave, as the TypeScript broker does (SPEC Appendix E.6). It wrote none, so in manual join mode (`swarm setup --join manual`) every session stayed dark to its hooks and its MCP server after `swarm join`: `relay_join` and `relay_whoami` answered "this session has not joined the relay", hooks made no claims, and steers stayed unread until the session ended.
