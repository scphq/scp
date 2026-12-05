---
"@scp-dev/cli": patch
---

The native broker keeps each proxy row's id when another machine swaps two handles in one mirror delta (`a` becomes `b` and `b` becomes `a`), as the TypeScript broker and the hubs do. It matched each view to the row that held the handle before the delta, so it rewrote both rows with the other agent's data and its views showed each agent under the other's id. Renames of one delta now apply together against the rows as they were before it, and a row linked to a moved parent follows it.
