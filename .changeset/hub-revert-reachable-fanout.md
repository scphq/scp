---
"@scp-dev/hub": patch
"@scp-dev/spec": patch
---

Revert the hub change that left historic offline agents out of hello and the full endpoints notification: an agent left out but still sending became unreachable for replies.
