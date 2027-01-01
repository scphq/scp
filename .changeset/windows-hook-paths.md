---
"@scp-dev/core": patch
"@scp-dev/broker": patch
"@scp-dev/cli": patch
---

On Windows, hook events now keep the session's transcript and working directory for drive-letter paths, installed hooks are recognised even if Node's program name differs in case, and a whole drive cannot be used as an attachment folder. Nothing changes on macOS or Linux.
