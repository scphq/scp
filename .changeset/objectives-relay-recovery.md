---
"@scp-dev/hub": patch
"scp-relay": patch
---

The self-hosted relay retries failed hand-backs of open work after machine removal, including after a restart. Cancelling a request during review releases its judge budget and no longer leaves a chat turn pending, an ask stuck or a later publish restricted to the previous audience. When review runs out of retries, the relay explains that resending an ask takes a new `client_id`.

The hosted and self-hosted relays suppress repeated live events and numbered chat messages on objectives dashboards. The hosted relay retries failed dashboard updates up to twice. A failed update or chat launch no longer interrupts other chats or prevents clients from receiving replies.
