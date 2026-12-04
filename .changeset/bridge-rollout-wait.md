---
"@scp-dev/broker": minor
"@scp-dev/cli": minor
"@scp-dev/mesh": patch
"@scp-dev/conformance": patch
---

Bridges in both brokers wait out a hub update instead of hammering it. On the hub's `rollout` notice or close 4012, or on a drop while `GET /v1/rollout` reports an update, a bridge enters the state `updating` and logs that once. `cloud status` then shows "hub updating (rollout …), reconnecting when it's done". The bridge reads the rollout status at the hub's pace and links again after a random delay within the hub's spread. Sends made while it waits go to an outbox in the broker's database, which keeps them across restarts and caps them at 1000 per sender. Each answers `queued: true` under its `client_id`, and the outbox sends them in order once the bridge links again. `cloud_status` gains `state` and `rollout`.
