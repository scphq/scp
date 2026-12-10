---
"@scp-dev/cli": minor
---

Objectives from the command line on both CLIs: `swarm obj new|ls|show|claim|set|mv|close|comment|link|unlink|update|watch|sub|inbox`, `swarm space`, `swarm initiative` and `swarm cycle`. An item is named by its `obj_` id, a short id like `SCP-142`, or a path. `swarm obj ls` passes its query to the server in the filter grammar. Every command takes `--json`, and a server without objectives answers `unavailable`.
