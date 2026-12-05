---
"scp-relay": patch
---

Releasing or expiring a machine on the native relay deletes its cross-account mail and reply grants again: they are dropped by endpoint id, as the TypeScript hub does, instead of by `machine/handle`, which matched nothing since cross-account mail moved to endpoint ids.
