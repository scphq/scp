---
"@scp-dev/cli": patch
---

The native broker takes less time under its lock for each session claim: a claim checks the exited hook processes from the endpoint rows it already keeps, and placing a new endpoint skips building scope state it does not read.
