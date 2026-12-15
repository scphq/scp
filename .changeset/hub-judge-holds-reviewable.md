---
"@scp-dev/hub": patch
"@scp-dev/broker": patch
"@scp-dev/core": patch
---

Stored holds stay reviewable and expire with judging off. Retrying the same message with its client ID returns the hold even after a policy change. The hub and TypeScript broker commit each release with its local delivery. Hub hosts without transactions refuse releases. The broker allows another release after a definite forwarding failure and reports unconfirmed delivery if a forward expires without an answer.
