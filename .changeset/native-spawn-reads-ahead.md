---
"@scp-dev/cli": patch
---

The native `swarm spawn` keeps reading a harness's output while up to 16 KiB of it waits for a slow reader, as the TypeScript CLI does, so the handback holds what the harness wrote even when the reader stops reading. It read the next chunk only after the previous one was written on, so a harness whose output arrived in two reads lost the second from its handback once the drain ran out.
