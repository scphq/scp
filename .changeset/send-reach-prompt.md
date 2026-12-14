---
"@scp-dev/core": patch
"@scp-dev/cli": patch
---

A send to a local agent that no hook or waker will show it to soon now says the message is stored for the recipient's next prompt instead of implying it was delivered. A delivery reports this with the optional `reach: "prompt"` field beside an unchanged `state`, so older clients keep their current wording. Receipts for a message nobody has seen yet read `not shown yet (sent 75s ago)`.
