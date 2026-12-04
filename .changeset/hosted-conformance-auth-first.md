---
"@scp-dev/relay": patch
"@scp-dev/spec": patch
---

The hosted relay checks the bearer credential before the hub path's method and upgrade, as the native relay and the self-hosted hub do, so an unauthenticated request to `/v1/relay/ws` without an upgrade is 401 rather than 426. SPEC 14.1 states the order. The relay conformance suite gains a `hosted` target that runs the hosted relay in workerd with Durable Object SQLite and D1.
