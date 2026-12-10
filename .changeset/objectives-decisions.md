---
"@scp-dev/spec": minor
"@scp-dev/core": minor
"@scp-dev/broker": minor
"@scp-dev/cli": patch
---

Objectives decisions and wakes (SPEC 21.10). `obj_context` returns in one call what a decision needs: the agent's open question, its last hand-back, linked PRs with checks and review, recent activity, related items and whether its lane can be woken. `obj_ask` asks the item's agent and stores the reply as the answer. `obj_wake` wakes the lane that worked on the item through the existing wakers, or asks the nearest live orchestrator for a fresh lane; a send back, a comment to the agent or a PR signal wakes it too, within rate limits. Items keep their `last_agent` after a hand-back. Side chats fork the agent's session at the decision for its human, on the agent's machine, with retention per space. A broker lists its own spaces by default and the org's with `home: "org"`.
