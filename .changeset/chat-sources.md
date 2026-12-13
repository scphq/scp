---
"@scp-dev/core": minor
"@scp-dev/hub": minor
"@scp-dev/broker": minor
"@scp-dev/spec": minor
"@scp-dev/cli": minor
---

A hub could start a side chat without usable history or show the wrong launch mode. With `chat_sources`, the agent's broker now reports which modes it can launch and checks the source again before starting. Session IDs and transcript paths stay on the machine.
