---
"@scp-dev/hub": patch
"@scp-dev/spec": patch
"scp-relay": patch
---

@scp-dev/hub 0.20.0 lost queued objectives mail (asks and status messages) when a bridge adopted its own direct client's endpoints. The hub now keeps that mail for replay when the same member made the direct claim and bound the bridge's machine. If the members differ or either is unknown, the hub deletes the mail and records an audit row for each affected endpoint with the number of deliveries dropped.

The native relay adds a nullable column to the SQLite and PostgreSQL endpoint tables to record the member who made each new direct claim. It drops the mail and records the audit row only when both members are known and differ. It keeps the mail if an older claim has no recorded member or the member who bound the bridge's machine is unknown. Repeating a claim on an older relay preserves the member recorded by the earlier claim.
