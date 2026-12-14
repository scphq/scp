---
"@scp-dev/cli": patch
"@scp-dev/spec": patch
"@scp-dev/mcp": patch
---

`swarm setup` now allows agy (Gemini / Antigravity) every relay tool except `relay_spawn`. On upgrade, `swarm setup` and `swarm up` mark the planned removal of `mcp(scp/relay_spawn)` with `!` if setup recorded adding it. `swarm up` stops before applying setup changes in that case. Run `swarm setup --write` to confirm, then rerun `swarm up`. Setup names each rule it removes and keeps your own rules.

If agy orchestrates workers, add `mcp(scp/relay_spawn)` to `permissions.allow` in `~/.gemini/antigravity-cli/settings.json` yourself after upgrading. Without permission, headless agy cannot spawn workers through MCP. Setup and headless launches through `swarm agy` or `swarm spawn -- agy -p` warn while any rule allows `relay_spawn`, because it can run any command without a prompt.
