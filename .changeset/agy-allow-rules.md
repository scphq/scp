---
"@scp-dev/cli": patch
"@scp-dev/spec": patch
---

`swarm setup` allowed agy (Gemini / Antigravity) every relay tool, `relay_spawn` included, so an agy agent could start any command without a prompt. It now allows only the messaging tools a spawned Claude or Grok worker gets, and a rerun removes the rules an earlier setup added for the other tools, keeping rules you added yourself. A headless agy is now denied `relay_spawn`, `relay_rules`, `relay_group` and the other non-messaging tools unless you allow them yourself.
