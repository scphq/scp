---
"@scp-dev/hub": patch
"@scp-dev/relay": patch
---

The hub's alarm asks about every open grant before it waits on any, and the hosted relay answers them with one D1 query per credential kind, so an org with more open credentials than D1's per-invocation query cap no longer has its later checks fail and its sockets closed.
