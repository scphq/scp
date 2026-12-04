---
"scp-relay": patch
"@scp-dev/spec": patch
---

The native relay applies a mirror's `active_at` and `incarnation` as the TypeScript hub does. A change to `active_at` alone is stored but no longer counted in `changed` or relayed to every other bridge; a malformed `active_at` is ignored instead of refusing the whole mirror; a human's is not kept. An incarnation without a `.` names no holder, so it no longer drops what the hub had queued for the endpoint. SPEC 14.2 states each rule.
