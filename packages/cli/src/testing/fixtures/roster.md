# Port roster
| lane | slice | branch | status |
|---|---|---|---|
| core | 0: core crate | feat/core-crate | MERGED #202 (crates 0.4.1) |
| broker1 | 1: broker skeleton + identity | feat/broker-identity | MERGED #205 |
| store | experimental storage backend | feat/broker-store | READY, PR in CI |
Merge rule: conventional titles; changesets for the crates.

| store | store, second pass | feat/broker-store | MERGED #276 (opt-in) |
| handoff | hand-off detection | fix/handoff | BROKEN confirmed; fix PR #307 |
| stall | release job stalls | fix/release-stall | running |
| bench | measurement only | (none) | DONE: slower under all concurrency |
