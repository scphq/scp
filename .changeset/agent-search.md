---
"@scp-dev/core": patch
"@scp-dev/broker": patch
"@scp-dev/hub": patch
"@scp-dev/mcp": patch
"@scp-dev/cli": patch
"@scp-dev/spec": patch
---

Use `swarm find <words...>` or the `query` parameter of local `relay_list` to find agents by handle, address, title, current step, directory or harness. When a direct send or ask returns `not_found`, the broker can suggest up to three reachable agents. Session guidance now asks agents to put their objective in the title and their current step in the now line.
