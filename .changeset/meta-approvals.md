---
"@scp-dev/cli": minor
"@scp-dev/broker": patch
"@scp-dev/spec": minor
---

`swarm meta --start claude` now shows the started orchestrator's Claude Code permission prompts, and those of the agents it starts, in its dock: the whole operation, escaped. Enter opens the selected prompt for review once it has been on screen for 600 ms; read it to its end, then Ctrl-T allows it once and Ctrl-X denies it. Either counts only pressed on its own, 600 ms after the review showed and, for Ctrl-T, with the whole operation read and its end on screen for 600 ms, and is sent 300 ms later unless another key comes first; arrows and page keys scroll the review, any other key ends it, and what you type goes to the message input. Reading it whole, in a dock wide enough to show it, is needed to allow only. Only the `swarm meta` that started the tree can answer, through its own connection, and approvals end when that connection closes. The native broker serves this and lists the `approvals` capability; `swarm setup` registers the `PermissionRequest` hook for Claude Code. Existing installs must rerun `swarm setup --write` to register that hook: until then no prompt reaches swarm meta, even though it says approvals are on. The TypeScript broker refuses an operator connection.
