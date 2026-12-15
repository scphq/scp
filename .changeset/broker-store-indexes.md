---
"@scp-dev/cli": patch
"@scp-dev/hub": patch
---

Speed up bridge relinks and reconciliation on large stores. The native broker uses a new index to find local endpoints within the mirror history window. Both brokers add the index to existing federated stores on startup.
