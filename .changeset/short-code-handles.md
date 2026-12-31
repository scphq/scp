---
"@scp-dev/spec": minor
"@scp-dev/core": minor
"@scp-dev/mcp": minor
"@scp-dev/cli": minor
---

On a fresh machine, `swarm up` and `swarm setup --write` give unnamed Claude Code and Codex sessions short codes like `claude-3fa9c2`. Other harnesses keep folder names for now because their claims lack the session id the broker needs to find the same agent on resume.

Existing installs keep folder names like `claude-fern`, as do fresh installs in CI or with `swarm up --token`. Run `swarm setup --handles code --write` to switch or `swarm setup --handles folder --write` to switch back. Switching leaves stored names intact.

In code mode, local and remote `swarm spawn` use six hex digits for unnamed workers of every harness. A Claude Code or Codex handle can change once at startup if a hook and the MCP server race, an unnamed launch carries a grant, or the MCP server still runs 2.2.4. Mail sent before the rename is still delivered. A later send to the old name fails with `not_found`. Clients offering `agent_search` see up to three closest reachable matches. The new name appears only if it ranks among them. The broker counts distinct matching tokens and breaks ties by presence, address and id.

A running 2.2.4 broker gives hooks folder names until restarted. If a hook times out, the start reminder may be missing. In code mode, a late claim followed by 30 minutes of silence can leave the session with a second row when a hook runs again.
