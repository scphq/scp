---
"@scp-dev/spec": minor
"@scp-dev/core": minor
"@scp-dev/cli": patch
---

`obj_records` takes `removed: true` for links and relations (SPEC 21.3): the listing then also holds the item's removed links or relations, each with `removed_at` and its `external` entries, in the same order and pages as before, and the answer carries `removed: true`. A mirror can so read the entry of a link or relation that was removed and push the removal. Any other value, or another record type, is `invalid_params`. A server from before the option ignores it and answers no `removed`, which tells a client to fall back. Both engines serve it on every store with no schema change, and `ObjectivesClient.records` takes `removed` in `@scp-dev/core` and in the native client.
