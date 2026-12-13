---
"@scp-dev/core": patch
"@scp-dev/broker": patch
"@scp-dev/hub": patch
"@scp-dev/mcp": patch
"@scp-dev/cli": patch
---

Bun loaded TypeScript sources from npm, so `@scp-dev/broker` failed under Bun starting in 0.8.0 with `Cannot find module '../../spec/schema/broker/hook-env.json'`. This also broke `swarm` under Bun starting with `@scp-dev/cli` 0.13.0. The published packages now load their built files from `dist` on every runtime and no longer ship `src`.
