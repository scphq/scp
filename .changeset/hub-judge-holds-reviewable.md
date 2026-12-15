---
"@scp-dev/hub": patch
"@scp-dev/broker": patch
"@scp-dev/core": patch
---

Stored holds stay reviewable and expire with judging off. Retrying the same message with its client ID returns the hold even after a policy change. The hub and TypeScript broker commit each release with its local delivery. Hub hosts without transactions refuse releases. The broker allows another release only after a definite forwarding failure. If delivery remains unconfirmed after a lost reply or internal hub error, the hold stays locked until expiry. The hosted dashboard shows unconfirmed holds and their expiry without review actions.
