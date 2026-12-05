---
"@scp-dev/cli": patch
---

`swarm muse` names a `muse serve` that fails with its stderr even when serve closes its pipes before it exits. It reported the closed pipe instead (`swarm: write EPIPE` or `muse serve closed`), on both engines. It now waits for serve to exit and says `muse serve failed` with what serve wrote. Under Node, the TypeScript CLI also keeps its exit code when the reader of its stderr has gone; an unhandled `EPIPE` on stderr used to turn any exit into 1.
