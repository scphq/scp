---
"@scp-dev/cli": patch
"@scp-dev/core": patch
"@scp-dev/spec": patch
---

The native broker now tells watchers that a spawned worker's handback arrived: a `fleet` `message` event with its id, thread, kind, sender, recipient and hop, never its text, filtered for scoped viewers like a send between the same endpoints. For a worker that joined, watchers then get its `done` status event and a linked broker updates the worker's mirrored row. When local traffic reporting is on (the default) and both endpoints are mirrored, a linked broker also reports the handback to the hub as local traffic of kind `handback`, so watchers on other machines and the dashboard see it too; a handback from the system endpoint, for a worker that never joined, is never reported. The native broker now also runs the spawner's waker at once and releases the root session's waiters when a handback arrives. The TypeScript broker already did all of this. The issuer still reads the output from its inbox. Both brokers now refuse `spawn_exit` with `not_found` for a grant minted without `spawn`, spent or not, which never hands back; an unknown grant, another caller and a revoked grant that was spent are refused first, as before.
