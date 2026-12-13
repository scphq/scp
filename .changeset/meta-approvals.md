---
"@scp-dev/cli": minor
"@scp-dev/broker": patch
"@scp-dev/spec": minor
---

`swarm meta --start claude` now shows the started orchestrator's Claude Code permission prompts, and those of the agents it starts, in its dock: the whole operation, escaped. Pick a prompt with an arrow key, read it to its end, then `a` allows it once and `d` denies it. Only the `swarm meta` that started the tree can answer, through its own connection, and approvals end when that connection closes. The native broker serves this and lists the `approvals` capability; `swarm setup` registers the `PermissionRequest` hook for Claude Code. Existing installs must rerun `swarm setup --write` to register that hook: until then no prompt reaches swarm meta, even though it says approvals are on. The TypeScript broker refuses an operator connection.
