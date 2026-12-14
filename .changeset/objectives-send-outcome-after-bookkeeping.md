---
"@scp-dev/broker": patch
"@scp-dev/hub": patch
---

The broker and hub preserve the result of a held or delivered Objectives ask if bookkeeping fails after the send. Retrying with the same `client_id` returns that result without sending again.
