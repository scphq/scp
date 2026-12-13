---
"@scp-dev/cli": patch
"@scp-dev/spec": patch
---

`swarm setup` allowed agy (Gemini / Antigravity) every relay tool, `relay_spawn` included, so an agy agent could start any command without a prompt. Setup now writes allow rules only for the messaging tools a spawned Claude or Grok worker gets. An existing install keeps its old rules until you run `swarm setup --write` again: that run removes the rules setup's record says it added, keeps the rules you added, and names with `!` any rule left that allows more relay tools (`mcp(scp/...)`, `mcp(scp/*)` or `mcp(*)`), without failing. `swarm agy` and `swarm spawn -- agy -p` warn while a rule allowing `relay_spawn` remains. Once those rules are gone, a headless agy is denied `relay_spawn` and the other non-messaging tools unless you allow them yourself.
