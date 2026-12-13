---
"@scp-dev/cli": minor
"@scp-dev/broker": patch
"@scp-dev/spec": minor
---

`swarm meta --start claude` now shows the started orchestrator's Claude Code permission prompts, and those of the agents it starts, in its dock: the whole operation, escaped, and `a` allows it once after you read it to its end, `d` denies it. Only the `swarm meta` that started the tree can answer, through its own connection, and approvals end when that connection closes. The native broker serves this and lists the `approvals` capability; `swarm setup` registers the `PermissionRequest` hook for Claude Code. The TypeScript broker refuses an operator connection.
