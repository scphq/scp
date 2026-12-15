---
"@scp-dev/hub": patch
"@scp-dev/broker": patch
"@scp-dev/core": patch
---

Stored holds stay reviewable and expire with judging off. Retrying the same message with its client ID returns the hold even after a policy change. The hub and TypeScript broker commit each release with its local delivery and still return success if the release audit or sender notice fails. A held turn now appears in chat in the same commit as its delivery, fixing a case where a console release failed after delivery and the turn never appeared. Hub hosts without transactions refuse releases. The hub returns success for stored sends and publishes even if a push or wake fails. A failed contact lookup or check counts only that contact's subscribers as refused. The broker allows another release only after a definite forwarding failure. If delivery remains unconfirmed after a lost reply or internal hub error, the hold stays locked until expiry. The hosted dashboard shows open holds newest first and lists unconfirmed deliveries with their expiry and no review actions.
