---
"@scp-dev/cli": patch
---

The TypeScript CLI no longer cuts off large output on its way out. A command now exits only once stdout and stderr took everything it wrote: under Bun a socket (a harness's piped stdio) lost whatever Bun still held, so `swarm list --all --json` of a few thousand endpoints reached the reader as truncated JSON, and on any runtime a pipe whose reader took more than ten seconds lost the rest. Output written with `console.log` (`relay`, `login`, `logout`, tables and the detached spawn line) goes through the same tracked stdout.
