---
"@scp-dev/cli": patch
---

The native broker's bridge mirrors a connected agent again after it has been idle for more than a day. Its full mirror and deltas left out every agent with no activity in the last day, including one whose session was still live, which the TypeScript bridge keeps. Other machines could then not reach that agent until it acted.
