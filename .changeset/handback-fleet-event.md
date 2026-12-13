---
"@scp-dev/cli": patch
"@scp-dev/spec": patch
---

The native broker now announces a spawned worker's handback to watchers with the same `fleet` `message` event a send gets, filtered the same way for scoped viewers, so `swarm watch` and a UI that follows the fleet show a worker's final result as it lands. The TypeScript broker already did. SPEC 9.3 now says so.
