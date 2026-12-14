---
"@scp-dev/cli": patch
---

Native hook connection retries now stop exactly one second before the hook deadline even when the clock ticks during the calculation.
