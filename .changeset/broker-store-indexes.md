---
"@scp-dev/cli": patch
"@scp-dev/hub": patch
---

The native broker uses a new index to find mirrored endpoints. On large stores, this reduces how much data the bridge reads from disk during each reconciliation tick when the store's pages are uncached.
