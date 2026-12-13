---
"@scp-dev/cli": patch
"@scp-dev/core": patch
"@scp-dev/spec": patch
---

The native broker now tells watchers that a spawned worker's handback arrived: a `fleet` `message` event with its id, thread, kind, sender, recipient and hop, never its text, filtered for scoped viewers like a send between the same endpoints, then the worker's `done` status event. A broker linked to a hub also reports the handback as local traffic of kind `handback`, so watchers on other machines and the dashboard see it as well. The TypeScript broker already did all of this. The issuer still reads the output from its inbox. Both brokers now refuse `spawn_exit` with `not_found` for a grant minted without `spawn`, which never hands back.
