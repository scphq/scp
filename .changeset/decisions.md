---
"@scp-dev/spec": minor
"@scp-dev/core": minor
"@scp-dev/broker": minor
"@scp-dev/hub": minor
"@scp-dev/mcp": minor
"@scp-dev/cli": minor
---

Agents can ask their machine's human for a decision (specification version 2.2). The new `relay_decide` tool sends a question with options, optionally marking one as recommended; the broker writes the readable body. The human can pick an option or answer in their own words, and the first answer settles the decision. Brokers list the `decisions` capability and serve a `decisions` method, which lists the human's open decisions. Message blocks show `decision` and `choice`. Decisions stay on the local broker: hubs ignore them, and bridges never forward them.

Setup pre-approves `relay_decide` for agy, and spawned Claude Code and Grok workers may call it, as they may the other relay messaging tools: agy now has 15 pre-approved relay tools.
