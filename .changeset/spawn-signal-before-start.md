---
"@scp-dev/cli": patch
---

`swarm spawn --fg` passes a signal on to the harness even when it comes just after the harness started, while the CLI is still setting up the run. The TypeScript CLI began listening for SIGINT, SIGQUIT, SIGTERM and SIGHUP only after the harness was running, so a signal in between ended the CLI and left the harness running without it. The router that hands a command to the native swarm as a child listens before it starts that child too.
