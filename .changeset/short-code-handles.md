---
"@scp-dev/spec": minor
"@scp-dev/core": minor
"@scp-dev/mcp": minor
"@scp-dev/cli": minor
---

On a fresh machine, `swarm up` and `swarm setup --write` give unnamed sessions short handles like `claude-3fa9c2`. In CI or with `swarm up --token`, fresh installs keep folder names and print how to switch.

Existing installs keep folder names like `claude-fern`. Run `swarm setup --handles code --write` to switch or `swarm setup --handles folder --write` to switch back. Changing `handles` leaves stored names intact.

With `handles: code`, a handle can still change once: when a hook and the MCP server of a resumed session race, or when a hook on the new broker meets a 2.2.4 MCP server. Mail sent to the first name is still delivered. Until an older running broker is restarted, a session started by a hook keeps a folder name. If the broker is too slow for a hook's time limit, the start reminder can be missing, and after 30 minutes of silence the session can get a second row.
