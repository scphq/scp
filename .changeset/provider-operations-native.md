---
"@scp-dev/cli": patch
"@scp-dev/spec": patch
"scp-relay": patch
---

With an upgraded HTTP objectives provider, the native broker now tracks each grant spent by the same worker separately. Retries survive restarts, and a delayed update for an earlier ask or chat turn can no longer overwrite or forget a newer use of the same key. If the provider changes or is downgraded while a failed turn awaits cleanup, the native broker releases the key at its original deadline and records the expiry in the audit log.

A malformed queue entry or saved send no longer blocks unrelated grants or cleanup of expired turns.
