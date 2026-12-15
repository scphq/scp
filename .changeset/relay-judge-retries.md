---
"scp-relay": patch
---

The relay no longer holds a delivered message or released topic publish again on a keyed retry, and reviewers see a missing hold if another decision or expiry wins the race.
