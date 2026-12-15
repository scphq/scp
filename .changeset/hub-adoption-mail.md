---
"@scp-dev/hub": patch
"@scp-dev/spec": patch
"scp-relay": patch
---

@scp-dev/hub 0.20.0 lost queued objectives mail (asks and status messages) when a bridge adopted its own direct client's endpoints. The hub now keeps that mail for replay when the controller stays the same. If the controller changes or is unknown, the hub deletes the mail and logs the number of deliveries dropped for each endpoint. The native relay now applies the same rule on SQLite and PostgreSQL, treating older direct claims with no recorded controller as unknown.
