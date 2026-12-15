---
"scp-relay": patch
---

The self-hosted relay now holds queued objectives mail while a recipient lacks access to its space. The mail becomes available again when access returns. When a different member re-claims an endpoint with a known previous claimant, the relay deletes that endpoint's queued objectives mail.
