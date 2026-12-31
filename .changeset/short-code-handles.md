---
"@scp-dev/spec": minor
"@scp-dev/core": minor
"@scp-dev/mcp": minor
"@scp-dev/cli": minor
---

Code mode gives short codes to Claude Code sessions and workers started with `swarm spawn`. Codex and other harnesses keep folder names for now because the broker cannot yet reclaim their resumed sessions by session ID in every setup. Claude Code gets a code like `claude-3fa9c2` when swarm's hooks are in its settings. Otherwise it normally keeps the folder name. On a fresh machine, `swarm up` and `swarm setup --write` install those hooks and select code mode. Only setup takes `--no-hooks`, which skips hook installation.

Existing installs keep folder names like `claude-fern`, as do fresh installs in CI or with `swarm up --token`. Run `swarm setup --handles code --write` to switch or `swarm setup --handles folder --write` to switch back. Switching to `code` never renames an existing row. After a switch back to `folder`, a resumed Claude Code session takes its folder name if its hook claims before its MCP server. If the MCP server claims first, the session keeps its code. Either way, it keeps the same row and its mail. After a rename, sending to the old code fails with `not_found`, which can list the new name.

In code mode, local and remote `swarm spawn` use six hex digits for unnamed workers of every harness. A Claude Code handle can change once at startup if a hook and the MCP server race or the MCP server still runs 2.2.4. Mail sent before the rename is still delivered. A later send to the old name fails with `not_found`. Clients offering `agent_search` see up to three closest reachable matches. The new name appears only if it ranks among them. The broker counts distinct matching tokens and breaks ties by presence, address and id.

A running 2.2.4 broker gives hooks folder names until restarted. If a hook times out, the start reminder may be missing. In code mode, a late claim followed by 30 minutes of silence can leave the session with a second row when a hook runs again.
