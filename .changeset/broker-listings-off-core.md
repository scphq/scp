---
"@scp-dev/cli": patch
---

The native broker answers `list`, `peers` and `agents` off its core lock. It settles what a listing writes and takes a read snapshot under the lock, then builds the listing from that snapshot while other requests go on, so a fleet of thousands of endpoints no longer queues every request behind each listing. The answer is the one the locked path gives at that moment.
