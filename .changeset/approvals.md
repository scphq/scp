---
"@scp-dev/cli": minor
"@scp-dev/broker": patch
"@scp-dev/spec": minor
---

The native broker serves operators and Claude Code permission prompts (SPEC sections 6.13 and 8.11) and lists the `approvals` capability. An operator connection mints a start grant; the broker then shows it the permission prompts of the agent that grant starts and of the agents that agent starts, each with its whole operation, and takes its allow-once or deny. Only the connection that started the tree can answer, and approvals end when it closes. No client in this repository is an operator yet. The native hook client sends a `PermissionRequest` only to a broker that lists `approvals` and otherwise prints nothing, so Claude Code's own dialog decides. `swarm setup` registers the `PermissionRequest` hook for Claude Code: existing installs must rerun `swarm setup --write` to register it. `swarm claude --bg` keeps the `SCP_ROOT` mark of a start grant that places a root through cleanup and `--resume`, and `--resume` finds a session's recorded mount only by its short id or its full session id (a `<id>.jsonl` path included), stopping with an error rather than taking the caller's name and grant when the session listing fails or the record cannot be read. The TypeScript broker refuses an operator connection.
