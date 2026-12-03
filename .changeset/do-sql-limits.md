---
"@scp-dev/core": patch
---

Add `doSql`, a wrapper that holds any `Sql` to Durable Object SQLite's per-statement limits (bound parameters, statement length, value size, LIKE pattern length) and counts what ran, so tests catch a query the hosted hub would refuse.
