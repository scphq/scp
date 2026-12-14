---
"@scp-dev/cli": patch
"scp-relay": patch
---

The Rust relay now finishes sending an Objectives ask or releasing a held ask if the caller stops waiting. Recipients get the live request, their replies link to the ask, and retries with the same client ID return the original result without sending again.
