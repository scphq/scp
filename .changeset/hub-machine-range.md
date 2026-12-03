---
"@scp-dev/hub": patch
---

Paths scoped to one machine (a bridge's hello adoption, close, full mirror, subscribe and machine expiry, and the check for a known other account) find its rows by a range on the `remote` index instead of comparing a substring of every endpoint, or walking every mirrored row through the token index.
