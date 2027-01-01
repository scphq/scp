---
"@scp-dev/spec": minor
"@scp-dev/core": minor
"@scp-dev/mcp": minor
"@scp-dev/cli": minor
---

Code mode gives short codes to Claude Code sessions and workers started with `swarm spawn`. Codex and other harnesses keep folder names for now because the broker cannot yet reclaim their resumed sessions by session ID in every setup. Claude Code gets a code like `claude-3fa9c2` when swarm's hooks are in its settings. Otherwise it normally keeps the folder name. On a fresh machine, `swarm up` and `swarm setup --write` install those hooks and select code mode. Only setup takes `--no-hooks`, which skips hook installation.

Existing installs keep folder names like `claude-fern`, as do fresh installs in CI or with `swarm up --token`. Run `swarm setup --handles code --write` to switch or `swarm setup --handles folder --write` to switch back. Switching itself renames nothing. After a switch back to `folder`, a resumed Claude Code session normally takes its folder name again, with a suffix if the name is taken, when its hook claims before its MCP server. It keeps its mail. Mail sent to the old code after that fails with `not_found`, which can list the new name.

In code mode, local and remote `swarm spawn` use six hex digits for unnamed workers of every harness. A Claude Code handle can change once at startup if a hook and the MCP server race or the MCP server is still an older version (2.2.6 or earlier). A session that already has two rows after a system time zone change followed by `/clear` (this also happens with folder names, where both rows keep their names) gets a new code for its second row when its MCP server restarts, and mail sent before that is kept. Mail sent before the rename is still delivered. A later send to the old name fails with `not_found`. Clients offering `agent_search` see up to three closest reachable matches. The new name appears only if it ranks among them. The broker counts distinct matching tokens and breaks ties by presence, address and id.

A broker from an older version (2.2.6 or earlier) that is still running can give hooks folder names until it is restarted. If a hook times out, the start reminder may be missing. In code mode, a late claim followed by 30 minutes of silence can leave the session with a second row when a hook runs again.
