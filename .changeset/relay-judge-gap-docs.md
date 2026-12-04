---
"scp-relay": patch
---

The native relay warns at startup when `JUDGE_MODEL`, `JUDGE_PROVIDER` or `JUDGE_API_KEY` is set: it has no relay judge, so it delivers unjudged and the setting does nothing. The self-hosting docs list what the native relay does not do yet (relay judge, remote MCP endpoint, immediate revocation, member removal and role changes, the signed-in console) and what its idle purge deletes.
