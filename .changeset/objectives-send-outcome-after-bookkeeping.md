---
"@scp-dev/broker": patch
"@scp-dev/hub": patch
---

The broker and hub keep the original result of an Objectives ask or chat turn if bookkeeping fails after delivery or a hold. Retrying with the same `client_id` returns that result without sending again.
