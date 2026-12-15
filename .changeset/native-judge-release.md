---
"@scp-dev/cli": patch
---

The native broker now commits a hold release and its local delivery in one transaction to prevent duplicate delivery after a restart. Brokers built with the `turso` feature refuse local hold releases on Turso, so use the built-in SQLite store for judging with holds.
