---
"@scp-dev/hub": minor
"@scp-dev/relay": minor
"@scp-dev/conformance": patch
"scp-relay": minor
---

Hubs hand bridges over on a restart instead of dropping them. The TypeScript hub and the self-hosted relay admit at most `bridgeHandshakes` bridges (default 8) at a time that have not finished their first full mirror. They turn the rest away with a `rollout` notice and close code 4012, so a bridge waits for a spread-out turn rather than all of them mirroring at once. The self-hosted relay sends every socket that notice and 4012 on SIGTERM, then answers `GET /v1/rollout` under a new id once it is back. The hosted relay serves `GET /v1/rollout` from KV and the edge cache, never from an org's hub, and takes rollout steps at `POST /v1/admin/rollout` with `ROLLOUT_SECRET`. `/health` reports the Worker version.
