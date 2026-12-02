---
"@scp-dev/cli": patch
"@scp-dev/broker": patch
---

Both brokers write `relay.db` with `PRAGMA synchronous = NORMAL` in WAL mode, so most commits skip the fsync of the WAL. The database stays intact through a crash or a power loss; a power loss can lose the last transactions before it.
