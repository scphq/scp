---
"@scp-dev/core": patch
"@scp-dev/broker": patch
"@scp-dev/cli": patch
---

The native broker now finds the human endpoint by its handle when it picks the view of a human without a terminal or an observer, and renders local addresses by the same handle rule as the TypeScript broker, so a retired human endpoint left by an earlier hub link renders as `local/_gone_<id>` instead of `local/`.
