---
"@scp-dev/core": minor
"@scp-dev/hub": minor
"@scp-dev/broker": minor
"@scp-dev/spec": minor
---

Spawn grants for an org objective now assign the worker on the hub and show the confirmed objective on the worker. A broker and hub that both support the mapping can retry it for up to a day without creating duplicate children. Claims still succeed when the hub is offline or the assignment is denied.
