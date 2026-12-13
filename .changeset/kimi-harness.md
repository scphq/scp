---
"@scp-dev/cli": minor
"@scp-dev/broker": minor
"@scp-dev/core": minor
"@scp-dev/spec": minor
---

`swarm setup` mounts the Kimi Code MCP shim in `~/.kimi-code/mcp.json` and installs hooks in `~/.kimi-code/config.toml`. Both `hooks install` and `mcp install` accept `--harness kimi`. New messages reach Kimi with each prompt. Only interactive Kimi sessions continue a held stop, once per turn. In print mode (`kimi -p`), Kimi drops a denied stop. Messages stay unread until the next prompt. Kimi stops never wait for running workers. The hook cannot tell the modes apart and a wait would hang `kimi -p`.

Upgrade the hooks and broker together. An older broker can repeat a message after a held stop or leave a worker result in the inbox without showing it on the next prompt.
