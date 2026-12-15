---
"@scp-dev/hub": patch
"@scp-dev/broker": patch
---

The hub and TypeScript broker return the delivered message ID and any redaction details even if the judge cannot save its audit entry or retry record.
