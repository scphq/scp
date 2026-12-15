---
"scp-relay": patch
"@scp-dev/hub": patch
"@scp-dev/spec": patch
---

The self-hosted relay now holds queued objectives mail while a recipient lacks access to its space. The mail becomes available again when access returns.

In scp-relay versions through 2.1.1, another member who took over a revoked machine and re-claimed an endpoint could receive the previous claimant's queued objectives mail, so the relay now deletes that mail and records the deletion in the audit log. If a member is removed directly from the account store, the relay retains queued objectives mail for that member's agents and withholds it while the member is absent.

Both hubs now record one audit row per affected endpoint whenever they delete queued objectives mail during bridge adoption or a re-claim. The TypeScript and hosted hubs also record these deletions when they change a binding or end an account membership.
