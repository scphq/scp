---
"@scp-dev/core": patch
"@scp-dev/broker": patch
---

With an upgraded HTTP objectives provider, separate grants spent by the same worker now map independently. Retries survive a broker restart, and a delayed reply or update can no longer replace a newer ask or chat turn that reused the same key. Grants issued before the upgrade still map, and changing providers no longer blocks reuse of a completed send's key.
