---
"@scp-dev/cli": minor
"@scp-dev/mcp": minor
"@scp-dev/core": minor
"@scp-dev/broker": patch
"@scp-dev/spec": patch
---

The fleet maps itself onto objectives. `swarm spawn` and `swarm claude --bg` ask the broker to map the new worker to an item under the spawner's own (`--obj`, `--obj-kind`, `--no-obj`, and `SCP_OBJECTIVES_FLEET=0` to turn it off), and a spawn's hand-back writes a hand-back comment, the GitHub links it names, In Review or Blocked, and gives the item back to the spawn parent. `swarm obj import-ledger` reads a feature ledger and a lane roster into initiatives, projects and issues (a dry run unless `--apply`; a second run changes nothing, and a person's edit is reported, never overwritten). `swarm obj wake` and `relay_objectives` `wake` wake the lane that worked on an item. `swarm obj pr-sync` reads a space's linked pull requests with your own `gh`, once the space sets `--pr-source gh`. A `swarm claude --bg` lane woken about an item resumes with the item's context, its open question and its last hand-back. `swarm obj-chat`, the launcher a broker starts for a side chat, reports with its launch token, answers with `obj_chat_reply`, and exits by itself when the chat ends, its endpoint is retired, or its broker stays away for a minute; it resumes its endpoint on a restarted broker, also after the refusals a stopping broker gives.
