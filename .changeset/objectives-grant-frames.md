---
"@scp-dev/broker": patch
"@scp-dev/cli": patch
---

A delayed assignment or closure event from an external provider could make an agent's current objective disappear. Both brokers now check the assignment and open state with the provider. They clear the objective if the provider refuses the read or reports no assignee. During a temporary outage or rate limit, the objective stays visible and repeated events share one pending retry.
