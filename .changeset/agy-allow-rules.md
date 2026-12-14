---
"@scp-dev/cli": patch
"@scp-dev/spec": patch
---

`swarm setup` now allows agy (Gemini / Antigravity) every relay tool except `relay_spawn`. On upgrade, `swarm setup` and `swarm up` mark the planned removal of `mcp(scp/relay_spawn)` with `!` if setup recorded adding it. `swarm up` stops before applying setup changes in that case. Run `swarm setup --write` to confirm, then rerun `swarm up`. Setup names each rule it removes and keeps your own rules.

Setup now names the agy settings file and leaves it untouched if it repeats the `permissions` or `allow` key. `swarm setup --undo` restores a blank settings file byte for byte.

If agy orchestrates workers, add `mcp(scp/relay_spawn)` to `permissions.allow` in `~/.gemini/antigravity-cli/settings.json` yourself after upgrading. Without permission, headless agy cannot spawn workers through MCP. Setup and headless launches through `swarm agy` or `swarm spawn -- agy -p` warn while any rule allows `relay_spawn`, because it can run any command without a prompt.
