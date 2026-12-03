---
"@scp-dev/cli": patch
---

The native broker no longer spins after linking to a hub with many endpoints. Reading an endpoint inside a transaction re-read every row the transaction had written so far, so a first sync of N remote endpoints read on the order of N² rows under the core lock. Rows written inside a transaction are now read again only after a rollback.
