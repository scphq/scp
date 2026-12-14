---
"@scp-dev/cli": patch
"@scp-dev/spec": patch
---

`swarm setup` now allows agy to use every relay tool except `relay_spawn`. If an earlier setup added `mcp(scp/relay_spawn)`, `swarm setup` marks it for removal with `!`. While removals are pending, `swarm up` keeps all agy rules unchanged and continues setup. Each run names the pending removals on stderr until `swarm setup --write` removes the rules and names each one. Setup keeps your own rules.

Setup now names the agy settings file and leaves it untouched if it repeats the `permissions` or `allow` key. `swarm setup --undo` restores a blank settings file byte for byte.

If agy orchestrates workers, add `mcp(scp/relay_spawn)` to `permissions.allow` in `~/.gemini/antigravity-cli/settings.json` yourself after upgrading. Without permission, headless agy cannot spawn workers through MCP. Setup and headless launches through `swarm agy` or `swarm spawn -- agy -p` warn while any rule allows `relay_spawn`, because it can run any command without a prompt.
