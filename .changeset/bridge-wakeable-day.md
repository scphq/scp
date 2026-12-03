---
"@scp-dev/broker": patch
"@scp-dev/spec": patch
"@scp-dev/cli": patch
---

A bridge's full mirror and deltas leave out a historic agent that a message can still wake (hibernated, revivable or with a wake) once a day has passed since its last activity, as they already left out historic offline agents with no wake. A broker that keeps thousands of stopped sessions revivable no longer pushes every one of them to the hub on each relink, or at each change to an old one. An agent that comes back is mirrored at its next change, as before. Both brokers behave alike.
