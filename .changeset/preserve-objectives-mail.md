---
"@scp-dev/hub": patch
"@scp-dev/spec": patch
"scp-relay": patch
---

A bridge without topic support now keeps unread objectives asks and status messages, and the hub logs any topic deliveries and subscriptions it drops when the bridge stops serving topics or takes over from direct clients.
