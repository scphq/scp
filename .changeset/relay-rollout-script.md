---
"@scp-dev/relay": minor
---

`bun run rollout` deploys the relay Worker gradually instead of all at once. It uploads a version, deploys it to 10% of the org hubs and then to all of them, and checks `/health` and `/v1/rollout` between the steps. It keeps `GET /v1/rollout` current through `POST /v1/admin/rollout`, and rolls back to the previous version if a check fails. A change to the Durable Object migrations falls back to a single `wrangler deploy`. The Deploy workflow uses the script and no longer redeploys the relay for broker-only changes.
