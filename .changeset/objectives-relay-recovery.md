---
"@scp-dev/hub": patch
"scp-relay": patch
---

The self-hosted relay retries failed hand-backs of open work after machine removal, including after a restart. Cancelling a send during review no longer leaves a chat turn pending, an ask stuck or a later request using the wrong result. The hosted and self-hosted relays also suppress repeated live events and chat messages on objectives dashboards.
