---
"@scp-dev/cli": patch
---

The new scp-pipe crate holds an owner-only named pipe transport for Windows: the state folder, the run lock, the discovery records, the listener and the client. Nothing uses it yet, so CLI behavior is unchanged.
