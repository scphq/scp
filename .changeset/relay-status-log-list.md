---
"scp-relay": patch
---

The native relay's `status`, `log` and `list` answer as SPEC and the TypeScript hub do. `status` keeps the state or note a call leaves out (a first status is `working`) instead of refusing a call without a state and blanking the note, and collapses the note to one line. `log` returns the newest 200 rows by default (it returned 100) and, given `since`, pages forward from it, `since: 0` included. `list` without `all` keeps the human whatever its presence.
