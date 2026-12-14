---
"@scp-dev/broker": patch
"@scp-dev/core": patch
---

The broker now queues each external Objectives ask's registration with its local request, so immediate replies count as answers even after review or a broker restart.
