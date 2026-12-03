---
"@scp-dev/cli": patch
---

The native broker no longer writes an endpoint's `last_seen` to the database on every call. It keeps the newest value in memory, where every row read already sees it, and writes the kept values in one statement before anything that reads or writes `last_seen` in SQL, before a transaction or a pinned read, and at least once a second.
