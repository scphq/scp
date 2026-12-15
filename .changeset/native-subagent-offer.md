---
"@scp-dev/cli": patch
---

The native broker offers a stopped subagent's mail to its root session's waker, as the TypeScript broker does, so that mail reaches the root without waiting for the next prompt. A subagent's intro now states that an inbox wait returns after at most 50 seconds and should be repeated.
