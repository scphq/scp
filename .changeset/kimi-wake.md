---
"@scp-dev/cli": minor
"@scp-dev/core": minor
"@scp-dev/spec": minor
---

`swarm kimi` runs Kimi Code headless with wake on: a `-p` prompt is its first turn and each new message resumes the same session as a turn (wake `kimi-resume`). A `kimi -p` worker under `swarm spawn` stays resumable like the other headless harnesses. Kimi's hooks report the session to resume through `SCP_KIMI_SESSION_FILE`.
