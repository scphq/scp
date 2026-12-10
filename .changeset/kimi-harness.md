---
"@scp-dev/cli": minor
"@scp-dev/spec": patch
---

Kimi Code is a harness: `swarm setup` mounts the MCP shim in `~/.kimi-code/mcp.json` and installs the hooks as `[[hooks]]` tables in `~/.kimi-code/config.toml`, and `hooks install` and `mcp install` take `--harness kimi`. New messages reach Kimi with each prompt, and a stop is held or handed a worker's message once per turn.
