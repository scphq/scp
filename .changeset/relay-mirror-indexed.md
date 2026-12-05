---
"scp-relay": patch
---

The native relay no longer closes a watching socket as a slow client while a mirror changes many rows: fleet events go out in one queue slot per call per watcher. A mirror without renames or an endpoints cap now loads only the rows its views name, their parents and link chains (and the machine's rows on the last part), so a part costs the same whatever the account's size, and wake holds read only waking rows.
