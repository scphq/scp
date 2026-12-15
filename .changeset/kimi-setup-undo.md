---
"@scp-dev/cli": patch
---

`swarm setup --undo --write` now removes Kimi's `mcp.json` and `config.toml` when setup created them and undo leaves them empty.
