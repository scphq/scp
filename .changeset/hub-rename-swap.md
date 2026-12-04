---
"@scp-dev/hub": patch
"@scp-dev/spec": patch
---

Renames in one mirror delta now apply together on the TypeScript hub, as on the Rust relay. When a machine swaps two agents' handles in one delta (`a` becomes `b` and `b` becomes `a`), each row keeps its id, so mail queued for an agent stays with it under its new handle. Before this change, the hub matched each view to the row that held the handle before, and queued mail went to the other agent.
