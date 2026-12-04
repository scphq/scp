---
"@scp-dev/hub": patch
"@scp-dev/spec": patch
"scp-relay": patch
---

An agent the hub left out of a bridge's `hello` and full `endpoints` notifications as historic, offline and without a wake now reaches the other bridges as soon as the hub sees it act. A message from or to it, or an event, sends the other bridges a delta with that agent after its parents, ahead of the message's delivery. Before this change, a machine that got a message from such an agent knew its sender only as an unplaced stand-in, and its new sends to that agent failed with `not_found` until its bridge linked again.
