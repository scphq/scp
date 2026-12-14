---
"@scp-dev/hub": patch
"@scp-dev/spec": patch
"scp-relay": patch
---

The hub no longer treats objectives asks and status messages as topic deliveries. When a bridge stops serving topics or takes over from direct clients without enabling topics, the hub logs how many unread publishes and subscriptions it drops.
