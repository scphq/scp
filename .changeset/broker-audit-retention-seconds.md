---
"@scp-dev/cli": patch
---

The native broker no longer fails a sweep, or its start, with "audit is append-only". It took the audit retention cutoff in milliseconds while the append-only trigger takes it in whole seconds, so a row inside that sub-second gap was asked for and refused. Both cutoffs now come from the database clock in whole seconds, as in the TypeScript broker.
