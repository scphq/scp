---
"@scp-dev/broker": patch
"@scp-dev/core": patch
"@scp-dev/mcp": patch
"@scp-dev/cli": patch
---

The CLI and MCP tools now reconnect once when a stopping broker refuses a request before running it. If the reply is lost, they retry reads, idempotent writes and writes with a deduplication key. This keeps inbox messages visible after a lost acknowledgement and prevents duplicate sends, asks and replies across a reconnect. For other writes they report that the outcome is unknown, so a dropped reply cannot cause a second change. A new spawn also retries installing its resume hold for up to ten seconds across a broker restart.

The broker client reports a local close immediately so the MCP server can reconnect before the next request. If reconnecting changes the endpoint, the MCP server retries only reads.

If shutdown interrupts an `ask`, the tools now say the message may have been sent. When `swarm ack` retries after losing a reply, it reports an unknown count (`null` in JSON) because the retry cannot recover the original count.
