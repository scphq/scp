---
"@scp-dev/cli": patch
---

The native broker serves topics as the TypeScript broker does: local topics `local/#<name>` with access levels, members, cursors, mute, retention and replay, and global topics `<org>/#<name>` forwarded to the hub with the core released. A publish is judged off the core lock, writes its deliveries, pair events and cursors in batches, and refuses a subscriber alone. A scoped viewer's log hides a row by the topic its writer recorded, so text like `#123` hides nothing.
