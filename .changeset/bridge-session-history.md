---
"@scp-dev/broker": patch
"@scp-dev/cli": patch
"@scp-dev/hub": patch
"@scp-dev/spec": patch
"scp-relay": patch
---

Peers see the latest session state after a reconnect, and the native broker keeps queued local delivery events across a relink. Both brokers honor longer and unlimited history windows for offline sessions. If extended history exceeds the hub's endpoint limit, the broker retries with one day of history and keeps that window across reconnects until the limit increases. Retired sessions stop advertising broker wakes to peers even if they aged out while disconnected. Their local wake settings stay unchanged.
