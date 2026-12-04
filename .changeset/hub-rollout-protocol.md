---
"@scp-dev/spec": minor
"@scp-dev/core": minor
"@scp-dev/cli": patch
---

The spec describes rolling hub updates. A hub that restarts, upgrades or is too busy to take another bridge sends a `rollout` notification and closes the bridge with 4012, rather than dropping it. It serves `GET /v1/rollout` so a waiting bridge knows when to link again, and it admits bridge handshakes up to `bridgeHandshakes` at a time. While a bridge waits, it keeps forwards in a local outbox and sends them once it links again. `@scp-dev/core` and the native core gain the close code, the notification and status types and `SendResult.queued`.
