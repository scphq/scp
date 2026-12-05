---
"scp-relay": patch
"@scp-dev/core": patch
"@scp-dev/hub": patch
"@scp-dev/spec": patch
---

Cross-account mail and reply grants follow the endpoint, not its handle, on the TypeScript hub and the Rust relay. Before, a hub kept an agent's messages from other accounts, its read position and its reply grants under `<machine>/<handle>`: after a rename the agent lost them, and a new agent that took the old handle saw the earlier agent's cross-account mail and could answer it with the earlier agent's grant. Now xinbox and xcursor rows are keyed by the recipient's endpoint id, the reply grant hashes the sending endpoint's id, and a migration on both stores (`xinbox_endpoint_ids` on the hub's SQLite, `0007` on the Rust relay's SQLite and Postgres) moves existing rows to the id of the endpoint holding the handle. A reply grant issued before the upgrade no longer bypasses scope; such a reply is admitted by scope as any other. `replyGrant` in `@scp-dev/core` takes the endpoint id in place of the address. SPEC 6.12 and 14.5 say so.
