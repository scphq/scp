---
"@scp-dev/cli": minor
"@scp-dev/mcp": minor
"@scp-dev/core": minor
"@scp-dev/hub": minor
"@scp-dev/spec": minor
"@scp-dev/relay": minor
"scp-relay": minor
---

Topics from the command line, as tools and on the dashboard. `swarm topic create|add|open|ls|rm`, `swarm sub`, `swarm unsub` and `swarm pub` run on both CLIs; a shell names a topic without its `#`. The MCP server has `relay_publish`, `relay_subscribe` and `relay_topics`. A message shown to an agent carries `via` with the topic it came through. The dashboards have a Topics tab with each global topic's subscribers, rate and newest retained messages without bodies, read from `GET /v1/dashboard/topics` on a self-hosted relay.
