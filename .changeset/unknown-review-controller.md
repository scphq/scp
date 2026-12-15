---
"@scp-dev/cli": patch
"@scp-dev/core": patch
"@scp-dev/hub": patch
---

Independent review now fails closed when a contribution cannot be attributed. An item whose creator, new owner or new agent has no identifiable controller can no longer be approved, and a requester who cannot be identified is refused. Hubs keep counting the last proven controller after a device is revoked, an agent leaves or a bridge takes over. A broker now attributes only its own local people and agents, so a mirrored remote person no longer counts as a reviewer there.
