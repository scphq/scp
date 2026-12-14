---
"@scp-dev/broker": patch
"@scp-dev/hub": patch
---

On both the broker and hub, a held Objectives ask keeps its held result if bookkeeping fails after the hold. Retrying with the same `client_id` returns that result without placing a second hold.
