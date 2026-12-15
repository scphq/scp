---
"@scp-dev/hub": patch
"@scp-dev/spec": patch
"scp-relay": patch
---

@scp-dev/hub 0.20.0 lost queued objectives mail (asks and status messages) when a bridge adopted its own direct client's endpoints. The hub now keeps that mail for replay when the controller stays the same. If the controller changes or is unknown, the hub deletes the mail and logs the number of deliveries dropped for each endpoint.

The native relay adds a nullable column to the SQLite and PostgreSQL endpoint tables to record the member who made each new direct claim. It drops and logs queued objectives mail only when both members are known and differ. Older claims with no recorded member keep their mail.
