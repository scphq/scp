---
"@scp-dev/cli": patch
"@scp-dev/broker": patch
---

A parked bridge that the hub turns away for an update stays parked: it keeps showing the refusal that parked it and its 5-minute cadence, instead of switching to the update wait. A relink requested while an attempt was under way still starts a fresh attempt at once when that attempt is turned away for an update or the hub stops answering it. A bridge that hung up on a hub that stopped answering, during its handshake too, reads the rollout status once in both brokers, and the native broker no longer reports a closed link as linked while it reads that status. `cloud_status` shows `state: "parked"` while a bridge is parked.
