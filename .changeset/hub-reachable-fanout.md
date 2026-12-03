---
"@scp-dev/hub": patch
"@scp-dev/spec": patch
"scp-relay": patch
---

A full mirror on the hub now sends offline a row mirrored hibernated that it leaves out, as it already did for live rows, so a historic hibernated agent a bridge no longer mirrors stops showing hibernated and calling the machine waker. A bridge's `hello` and the full `endpoints` notification after a full mirror leave out other machines' agents that are historic, offline, not hibernated and carry no wake, the rows a bridge's own full mirror leaves out, and the full notification still carries every row the mirror changed. A machine with thousands of old rows no longer makes each of its reconnects resend all of them to every other bridge, and the hosted hub encodes each fan-out frame once.
