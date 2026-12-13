---
"@scp-dev/core": minor
"@scp-dev/hub": minor
"@scp-dev/spec": minor
"@scp-dev/relay": minor
---

Hosted and embedded TypeScript hubs now support independent review before Done. A member and the agents on all machines they bind share one identity for review. Removing and rejoining an organization invalidates outstanding reviews bound to the old membership.

Upgrade every writer before enabling required review. SQLite hubs install persistent guards against older writers, and enabling review permanently fences clients of engines without review support. Request fresh review after a downgrade.
