---
"@scp-dev/cli": minor
"@scp-dev/spec": minor
---

Kimi Code is a harness: `swarm setup` mounts the MCP shim in `~/.kimi-code/mcp.json` and installs the hooks as `[[hooks]]` tables in `~/.kimi-code/config.toml`, and `hooks install` and `mcp install` take `--harness kimi`. New messages reach Kimi with each prompt. In interactive sessions only, the stop hook can hold a stop or deliver a worker's message once per turn.
