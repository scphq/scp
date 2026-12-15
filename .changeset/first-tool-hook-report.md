---
"@scp-dev/core": patch
"@scp-dev/broker": patch
"@scp-dev/mcp": patch
"@scp-dev/cli": patch
---

`swarm status`, `swarm list` and `relay_list` show which local agents have called a relay tool without reporting a swarm hook. The note clears as soon as a hook reports.
