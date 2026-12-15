---
"@scp-dev/broker": patch
"@scp-dev/cli": patch
"@scp-dev/core": patch
"@scp-dev/mcp": patch
---

When you send a message to a running local agent, the result says `stored for its next prompt` only if no waker, wake, waiting call, held stop or running turn can show it sooner. The optional `reach: "prompt"` field appears alongside an unchanged `state`, so older clients keep their usual wording. Receipts now show how long an unseen message has been waiting, for example `not shown yet (sent 75s ago)`.
