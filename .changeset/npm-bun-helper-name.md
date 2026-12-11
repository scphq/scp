---
"@scp-dev/cli": patch
---

A helper script run by a bun installed from npm keeps its lead's authority. npm's bun is an executable named `bun.exe` on every platform, and a process started by that path (as `process.execPath` gives it) was not recognized as an interpreter: the walk from a shell to its harness stopped at the helper, so `swarm` under it had no session, and a harness started through that bun was not detected. Both engines now read `bun.exe` as `bun`.
