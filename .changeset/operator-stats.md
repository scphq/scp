---
"@scp-dev/core": minor
"@scp-dev/hub": minor
"@scp-dev/relay": minor
---

Operators read counts across every org at `GET /v1/admin/stats?weeks=N`, with the rollout secret as a bearer: orgs, users, memberships, devices and tokens, each org hub's endpoints, machines, messages, pending deliveries and holds, and per-week activity, never a body, address or email. `RelayHub.stats(since)` gives one hub's numbers; the hub counts stored messages and bridge-reported local deliveries per ISO week from now on, starting from the messages it still holds. `RelayCore.endpointCounts(since)` counts presence and activity without building views.
