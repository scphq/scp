---
"@scp-dev/core": patch
"@scp-dev/hub": patch
---

Pass id lists to SQL as one JSON parameter, so a hosted hub with more than about 100 listed endpoints no longer fails `watch` and bridge handshakes on the Durable Object's bound-parameter limit.
