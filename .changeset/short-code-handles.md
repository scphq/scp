---
"@scp-dev/spec": minor
"@scp-dev/core": minor
"@scp-dev/mcp": minor
"@scp-dev/cli": minor
---

On a fresh machine, `swarm up` and `swarm setup --write` give unnamed sessions short handles like `claude-3fa9c2`. In CI or with `swarm up --token`, fresh installs keep folder names and print how to switch.

Existing installs keep folder names like `claude-fern`. Run `swarm setup --handles code --write` to switch or `swarm setup --handles folder --write` to switch back. Changing `handles` leaves stored names intact.

In code mode, resuming an unnamed session outside Claude Code and Codex in a new process gives it a new code and leaves unread mail at the old address.

In code mode, a handle can change once at startup if a hook and the MCP server race, an unnamed launch carries a grant, or the MCP server still runs 2.2.4. Mail sent before the change is kept. A later `swarm send` to the old name is refused and lists the new one among possible matches. A running 2.2.4 broker gives hooks folder names until restarted. If a hook times out, the start reminder may be missing and the session can get a second row after 30 minutes of silence.
